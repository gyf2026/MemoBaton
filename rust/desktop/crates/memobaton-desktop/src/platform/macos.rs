//! macOS native adapters:
//! - Keychain via `/usr/bin/security -i` (secrets passed over stdin, never in argv/logs)
//! - LaunchAgent plist autostart (`~/Library/LaunchAgents/org.memobaton.desktop.plist`)
//! - AVFoundation microphone permission status & prompt (`AVCaptureDevice`)
//! - Real `cpal` CoreAudio microphone capture (`CoreAudioCaptureHook` backed by `CpalCaptureSource`)
//! - Native AppKit `NSStatusBar` menu bar tray item with template icon and NSEvent pumping
//! - `open` browser helper

use memobaton_desktop_core::audio::{AudioCaptureSource, AudioError, CapturedFrame};
use memobaton_desktop_core::capture::CpalCaptureSource;
use memobaton_desktop_core::platform::{
    AutostartAdapter, DeviceEvent, DeviceMonitor, MicPermission, PermissionsAdapter,
    PlatformError, SecretStore, TrayAction, TrayAdapter, TrayMenuState,
};
#[cfg(target_os = "macos")]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
use std::sync::Mutex;

pub const DEFAULT_LAUNCH_AGENT_LABEL: &str = "org.memobaton.desktop";
pub const LEGACY_LAUNCH_AGENT_LABEL: &str = "org.memophin.desktop";
pub const DEFAULT_KEYCHAIN_SERVICE: &str = "org.memobaton.desktop";
pub const LEGACY_KEYCHAIN_SERVICE: &str = "org.memophin.desktop";

/// Build a macOS LaunchAgent property list (pure helper, unit-testable on any OS).
pub fn build_launch_agent_plist(label: &str, executable: &Path, args: &[&str]) -> String {
    let mut program_args = format!(
        "        <string>{}</string>\n",
        xml_escape(&executable.display().to_string())
    );
    for a in args {
        program_args.push_str(&format!("        <string>{}</string>\n", xml_escape(a)));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{program_args}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#,
        label = xml_escape(label),
        program_args = program_args,
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Escape an argument for `/usr/bin/security -i` stdin command mode.
pub fn escape_security_arg(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// Map Apple `AVAuthorizationStatus` raw integer to `MicPermission` (unit-testable on any OS).
pub fn map_av_authorization_status(raw: i64) -> MicPermission {
    match raw {
        0 => MicPermission::NotDetermined,
        1 => MicPermission::Restricted,
        2 => MicPermission::Denied,
        3 => MicPermission::Granted,
        _ => MicPermission::Unknown,
    }
}

pub use super::{build_tray_menu_model, TrayMenuModel};

pub fn preferred_language_tag() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        return appkit::preferred_language_tag();
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn show_panel_window(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        return appkit::show_panel_window(url);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = url;
        Err("macOS panel window unavailable".into())
    }
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) fn verify_delegate_selectors_for_test() -> bool {
    appkit::verify_delegate_selectors_for_test()
}

/// macOS Keychain secret store (writes to primary service, reads fallback from legacy service).
/// Caches lookups in memory to avoid spawning `/usr/bin/security` on every 10s audio clip.
pub struct MacOsKeychainStore {
    service: String,
    legacy_service: Option<String>,
    cache: std::sync::Mutex<(u64, std::collections::HashMap<String, Option<String>>)>,
}

impl MacOsKeychainStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            legacy_service: None,
            cache: std::sync::Mutex::new((0, std::collections::HashMap::new())),
        }
    }

    pub fn with_legacy(service: impl Into<String>, legacy_service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            legacy_service: Some(legacy_service.into()),
            cache: std::sync::Mutex::new((0, std::collections::HashMap::new())),
        }
    }

    #[cfg(target_os = "macos")]
    fn find_password(service: &str, key: &str) -> Result<Option<String>, PlatformError> {
        let output = Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-s",
                service,
                "-a",
                key,
                "-w",
            ])
            .output()?;
        if output.status.code() == Some(44) {
            return Ok(None); // errSecItemNotFound
        }
        if !output.status.success() {
            return Err(PlatformError::SecretStore(format!(
                "security find-generic-password exited with {}",
                output.status
            )));
        }
        let secret = String::from_utf8_lossy(&output.stdout)
            .trim_end_matches(&['\r', '\n'][..])
            .to_string();
        Ok(Some(secret))
    }

    #[cfg(target_os = "macos")]
    fn delete_password(service: &str, key: &str) -> Result<(), PlatformError> {
        let output = Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", service, "-a", key])
            .output()?;
        if output.status.code() == Some(44) || output.status.success() {
            return Ok(());
        }
        Err(PlatformError::SecretStore(format!(
            "security delete-generic-password exited with {}",
            output.status
        )))
    }
}

impl SecretStore for MacOsKeychainStore {
    fn get(&self, key: &str) -> Result<Option<String>, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            let gen = {
                let guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(hit) = guard.1.get(key).cloned() {
                    return Ok(hit);
                }
                guard.0
            };
            let found = if let Some(val) = Self::find_password(&self.service, key)? {
                Some(val)
            } else if let Some(ref legacy) = self.legacy_service {
                if legacy != &self.service {
                    Self::find_password(legacy, key)?
                } else {
                    None
                }
            } else {
                None
            };
            let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if guard.0 == gen {
                guard.1.insert(key.to_string(), found.clone());
            }
            return Ok(found);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (&self.service, &self.legacy_service, key);
            Err(PlatformError::SecretStore(
                "macOS Keychain is only available on macOS".into(),
            ))
        }
    }

    fn set(&self, key: &str, secret: &str) -> Result<(), PlatformError> {
        if self.service.chars().any(|c| matches!(c, '\r' | '\n' | '\0'))
            || key.chars().any(|c| matches!(c, '\r' | '\n' | '\0'))
            || secret.chars().any(|c| matches!(c, '\r' | '\n' | '\0'))
        {
            return Err(PlatformError::SecretStore(
                "keychain entry contains forbidden control characters".into(),
            ));
        }
        #[cfg(target_os = "macos")]
        {
            // Feed secret via stdin to `security -i` so it never appears in process argv.
            let line = format!(
                "add-generic-password -U -s {} -a {} -w {}\n",
                escape_security_arg(&self.service),
                escape_security_arg(key),
                escape_security_arg(secret)
            );
            let mut child = Command::new("/usr/bin/security")
                .arg("-i")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(line.as_bytes())?;
            }
            let output = child.wait_with_output()?;
            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr);
                return Err(PlatformError::SecretStore(format!(
                    "keychain write failed: {}",
                    err.trim()
                )));
            }
            let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            guard.0 = guard.0.wrapping_add(1);
            guard.1.insert(key.to_string(), Some(secret.to_string()));
            return Ok(());
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (&self.service, &self.legacy_service, key, secret);
            Err(PlatformError::SecretStore(
                "macOS Keychain is only available on macOS".into(),
            ))
        }
    }

    fn delete(&self, key: &str) -> Result<(), PlatformError> {
        #[cfg(target_os = "macos")]
        {
            Self::delete_password(&self.service, key)?;
            if let Some(ref legacy) = self.legacy_service {
                if legacy != &self.service {
                    let _ = Self::delete_password(legacy, key);
                }
            }
            let mut guard = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            guard.0 = guard.0.wrapping_add(1);
            guard.1.remove(key);
            return Ok(());
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (&self.service, &self.legacy_service, key);
            Ok(())
        }
    }
}

/// macOS LaunchAgent login item adapter.
pub struct MacOsLaunchAgent {
    label: String,
    plist_path: PathBuf,
    legacy_plist_path: Option<PathBuf>,
    executable: PathBuf,
    args: Vec<String>,
}

impl MacOsLaunchAgent {
    pub fn new(label: impl Into<String>, plist_path: PathBuf, executable: PathBuf) -> Self {
        Self {
            label: label.into(),
            plist_path,
            legacy_plist_path: None,
            executable,
            args: vec!["start".into()],
        }
    }

    pub fn with_legacy_plist(mut self, legacy_plist_path: PathBuf) -> Self {
        self.legacy_plist_path = Some(legacy_plist_path);
        self
    }

    pub fn for_profile(suffix: &str, args: Vec<String>) -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let agents_dir = home.join("Library/LaunchAgents");
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("memobaton-desktop"));
        let label = format!("{DEFAULT_LAUNCH_AGENT_LABEL}{suffix}");
        let path = agents_dir.join(format!("{label}.plist"));
        let mut item = Self::new(label, path, exe);
        item.args = args;
        item
    }

    pub fn plist_path(&self) -> &Path {
        &self.plist_path
    }

    fn cleanup_legacy_plist(&self) {
        let Some(ref legacy) = self.legacy_plist_path else {
            return;
        };
        if legacy == &self.plist_path || !legacy.is_file() {
            return;
        }
        #[cfg(target_os = "macos")]
        {
            let _ = Command::new("/bin/launchctl")
                .args(["unload", "-w"])
                .arg(legacy)
                .status();
        }
        let _ = std::fs::remove_file(legacy);
    }
}

impl AutostartAdapter for MacOsLaunchAgent {
    fn is_enabled(&self) -> Result<bool, PlatformError> {
        Ok(self.plist_path.is_file())
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), PlatformError> {
        // Always clean up stale legacy LaunchAgent plist on enable or disable.
        self.cleanup_legacy_plist();
        if enabled {
            if let Some(parent) = self.plist_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // RunAtLoad takes effect at next login. Loading or unloading the job
            // here would spawn a second host or terminate the running recorder.
            let args = self.args.iter().map(String::as_str).collect::<Vec<_>>();
            let plist = build_launch_agent_plist(&self.label, &self.executable, &args);
            std::fs::write(&self.plist_path, plist)?;
        } else {
            match std::fs::remove_file(&self.plist_path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(PlatformError::Io(e)),
            }
        }
        Ok(())
    }
}

/// macOS menu bar / tray status adapter.
///
/// Uses native AppKit `NSStatusBar` when running on the main thread with `headless == false`.
/// Updates invoked from background worker threads are queued in `pending_model` and applied
/// on the main thread inside `pump_events()` so status updates are never dropped.
/// Gracefully falls back to debug logging in headless CLI/SSH/CI sessions or non-main threads.
pub struct MacOsTrayAdapter {
    last: Mutex<Option<TrayMenuState>>,
    pending_model: Mutex<Option<TrayMenuModel>>,
    #[cfg(target_os = "macos")]
    native: Mutex<Option<appkit::StatusBarHandle>>,
    headless: bool,
}

impl Default for MacOsTrayAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsTrayAdapter {
    pub fn new() -> Self {
        Self::with_mode(true)
    }

    pub fn with_mode(headless: bool) -> Self {
        #[cfg(target_os = "macos")]
        let native = if !headless && appkit::can_init_status_bar() {
            match appkit::StatusBarHandle::create() {
                Ok(h) => {
                    tracing::info!("macOS menu bar status item initialized");
                    Some(h)
                }
                Err(err) => {
                    tracing::warn!(error = %err, "macOS menu bar unavailable; running headless");
                    None
                }
            }
        } else {
            None
        };
        Self {
            last: Mutex::new(None),
            pending_model: Mutex::new(None),
            #[cfg(target_os = "macos")]
            native: Mutex::new(native),
            headless,
        }
    }

    pub fn has_pending_update(&self) -> bool {
        self.pending_model.lock().unwrap().is_some()
    }

    pub fn take_pending_model(&self) -> Option<TrayMenuModel> {
        self.pending_model.lock().unwrap().take()
    }

    pub fn is_native_active(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.native.lock().unwrap().is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = self.headless;
            false
        }
    }
}

impl TrayAdapter for MacOsTrayAdapter {
    fn update(&self, state: &TrayMenuState) -> Result<(), PlatformError> {
        let changed = {
            let mut guard = self.last.lock().unwrap();
            if guard.as_ref() != Some(state) {
                *guard = Some(state.clone());
                true
            } else {
                false
            }
        };
        if !changed {
            return Ok(());
        }
        let model = build_tray_menu_model(state);
        tracing::debug!(
            title = %model.status_title,
            tooltip = %model.tooltip,
            pending = state.pending_uploads,
            "macos tray updated"
        );
        #[cfg(target_os = "macos")]
        {
            let native_guard = self.native.lock().unwrap();
            if let Some(handle) = native_guard.as_ref() {
                if appkit::can_init_status_bar() {
                    *self.pending_model.lock().unwrap() = None;
                    handle.apply(&model);
                } else {
                    *self.pending_model.lock().unwrap() = Some(model);
                }
            }
        }
        let _ = self.headless;
        Ok(())
    }

    fn poll_actions(&self) -> Vec<TrayAction> {
        #[cfg(target_os = "macos")]
        {
            appkit::drain_actions()
        }
        #[cfg(not(target_os = "macos"))]
        {
            Vec::new()
        }
    }

    fn pump_events(&self) {
        #[cfg(target_os = "macos")]
        {
            if appkit::can_init_status_bar() {
                let pending = self.pending_model.lock().unwrap().take();
                let native_guard = self.native.lock().unwrap();
                if let Some(handle) = native_guard.as_ref() {
                    if let Some(model) = pending {
                        handle.apply(&model);
                    }
                    appkit::pump_events_once();
                } else if let Some(model) = pending {
                    *self.pending_model.lock().unwrap() = Some(model);
                }
            }
        }
    }

    fn shutdown(&self) {
        #[cfg(target_os = "macos")]
        {
            self.pending_model.lock().unwrap().take();
            self.native.lock().unwrap().take();
        }
    }
}

/// macOS CoreAudio device & power event monitor adapter.
pub struct MacOsDeviceMonitor {
    last_mic: Mutex<Option<String>>,
    queued_events: Mutex<Vec<DeviceEvent>>,
}

impl Default for MacOsDeviceMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsDeviceMonitor {
    pub fn new() -> Self {
        Self {
            last_mic: Mutex::new(None),
            queued_events: Mutex::new(Vec::new()),
        }
    }

    pub fn push_power_event(&self, event: DeviceEvent) {
        self.queued_events.lock().unwrap().push(event);
    }
}

impl DeviceMonitor for MacOsDeviceMonitor {
    fn current_default_mic(&self) -> Result<Option<String>, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            return Ok(CpalCaptureSource::default_input_device_name());
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(None)
        }
    }

    fn poll_events(&self) -> Result<Vec<DeviceEvent>, PlatformError> {
        let mut events: Vec<DeviceEvent> =
            std::mem::take(&mut *self.queued_events.lock().unwrap());
        let current = self.current_default_mic()?;
        let mut last = self.last_mic.lock().unwrap();
        if *last != current {
            if let Some(old) = last.as_ref() {
                if current.is_none() {
                    events.push(DeviceEvent::MicDisconnected {
                        device_name: old.clone(),
                    });
                }
            }
            events.push(DeviceEvent::MicChanged {
                device_name: current.clone(),
            });
            *last = current;
        }
        Ok(events)
    }
}

/// macOS microphone permission adapter backed by AVFoundation `AVCaptureDevice`.
pub struct MacOsPermissions;

impl Default for MacOsPermissions {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsPermissions {
    pub fn new() -> Self {
        Self
    }
}

impl PermissionsAdapter for MacOsPermissions {
    fn microphone_status(&self) -> Result<MicPermission, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            return Ok(avfoundation::microphone_auth_status());
        }
        #[cfg(not(target_os = "macos"))]
        {
            Ok(MicPermission::Unknown)
        }
    }

    fn request_microphone(&self) -> Result<MicPermission, PlatformError> {
        #[cfg(target_os = "macos")]
        {
            return Ok(avfoundation::request_microphone_access());
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.microphone_status()
        }
    }
}

/// Real CoreAudio microphone capture source backed by `cpal` (`CpalCaptureSource`).
/// Calling `stop()` synchronously drops the underlying `cpal::Stream` to release the microphone.
pub struct CoreAudioCaptureHook {
    inner: CpalCaptureSource,
}

impl CoreAudioCaptureHook {
    pub fn new(device: impl Into<String>) -> Self {
        let name = device.into();
        let pref = if name.trim().is_empty() || name == "default-input" {
            None
        } else {
            Some(name)
        };
        Self {
            inner: CpalCaptureSource::new(pref),
        }
    }

    pub fn default_device() -> Self {
        Self {
            inner: CpalCaptureSource::new(None),
        }
    }

    pub fn last_error(&self) -> Option<String> {
        self.inner.last_error()
    }
}

impl AudioCaptureSource for CoreAudioCaptureHook {
    fn follows_default(&self) -> bool {
        self.inner.follows_default()
    }

    fn device_name(&self) -> String {
        self.inner.device_name()
    }

    fn start(&mut self) -> Result<(), AudioError> {
        self.inner.start()
    }

    fn next_frame(&mut self) -> Result<Option<CapturedFrame>, AudioError> {
        self.inner.next_frame()
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        self.inner.stop()
    }

    fn is_active(&self) -> bool {
        self.inner.is_active()
    }
}

#[cfg(target_os = "macos")]
pub fn open_browser(url: &str) -> Result<(), String> {
    Command::new("/usr/bin/open")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("failed to launch browser via open: {e}"))
}

#[cfg(target_os = "macos")]
mod avfoundation {
    use super::map_av_authorization_status;
    use memobaton_desktop_core::platform::MicPermission;
    use std::ffi::{c_char, c_void};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::Duration;

    const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;

    #[link(name = "AVFoundation", kind = "framework")]
    extern "C" {
        static AVMediaTypeAudio: *mut c_void;
    }

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
    }

    extern "C" {
        static _NSConcreteStackBlock: *const c_void;
        fn _Block_copy(block: *const c_void) -> *mut c_void;
        fn _Block_release(block: *const c_void);
    }

    type PermTxSlot = Mutex<Option<mpsc::SyncSender<bool>>>;

    #[repr(C)]
    struct BlockDescriptor {
        reserved: usize,
        size: usize,
        copy_helper: Option<extern "C" fn(*mut c_void, *const c_void)>,
        dispose_helper: Option<extern "C" fn(*mut c_void)>,
    }

    #[repr(C)]
    struct AudioPermBlock {
        isa: *const c_void,
        flags: i32,
        reserved: i32,
        invoke: extern "C" fn(*mut AudioPermBlock, i8),
        descriptor: *const BlockDescriptor,
        ctx: *mut c_void,
    }

    extern "C" fn block_copy(dst: *mut c_void, src: *const c_void) {
        unsafe {
            let dst_b = dst as *mut AudioPermBlock;
            let src_b = src as *const AudioPermBlock;
            let ctx = (*src_b).ctx as *const PermTxSlot;
            if !ctx.is_null() {
                Arc::increment_strong_count(ctx);
            }
            (*dst_b).ctx = ctx as *mut c_void;
        }
    }

    extern "C" fn block_dispose(src: *mut c_void) {
        unsafe {
            let src_b = src as *const AudioPermBlock;
            let ctx = (*src_b).ctx as *const PermTxSlot;
            if !ctx.is_null() {
                drop(Arc::from_raw(ctx));
            }
        }
    }

    extern "C" fn block_invoke(block: *mut AudioPermBlock, granted: i8) {
        unsafe {
            let ctx = (*block).ctx as *const PermTxSlot;
            if !ctx.is_null() {
                if let Ok(mut guard) = (*ctx).lock() {
                    if let Some(tx) = guard.take() {
                        let _ = tx.send(granted != 0);
                    }
                }
            }
        }
    }

    static BLOCK_DESCRIPTOR: BlockDescriptor = BlockDescriptor {
        reserved: 0,
        size: std::mem::size_of::<AudioPermBlock>(),
        copy_helper: Some(block_copy),
        dispose_helper: Some(block_dispose),
    };

    pub fn microphone_auth_status() -> MicPermission {
        unsafe {
            let cls = objc_getClass(b"AVCaptureDevice\0".as_ptr() as *const c_char);
            if cls.is_null() {
                return MicPermission::Unknown;
            }
            let sel =
                sel_registerName(b"authorizationStatusForMediaType:\0".as_ptr() as *const c_char);
            let f: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i64 =
                std::mem::transmute(objc_msgSend as *const ());
            let raw = f(cls, sel, AVMediaTypeAudio);
            map_av_authorization_status(raw)
        }
    }

    pub fn request_microphone_access() -> MicPermission {
        let current = microphone_auth_status();
        if current != MicPermission::NotDetermined {
            return current;
        }
        unsafe {
            let cls = objc_getClass(b"AVCaptureDevice\0".as_ptr() as *const c_char);
            if cls.is_null() {
                return MicPermission::Unknown;
            }
            let (tx, rx) = mpsc::sync_channel::<bool>(1);
            let slot: Arc<PermTxSlot> = Arc::new(Mutex::new(Some(tx)));
            let raw_ctx = Arc::into_raw(slot.clone()) as *mut c_void;
            let stack_block = AudioPermBlock {
                isa: &_NSConcreteStackBlock as *const _ as *const c_void,
                flags: BLOCK_HAS_COPY_DISPOSE,
                reserved: 0,
                invoke: block_invoke,
                descriptor: &BLOCK_DESCRIPTOR,
                ctx: raw_ctx,
            };
            let heap_block = _Block_copy(&stack_block as *const _ as *const c_void);
            // Release the stack block's raw Arc reference; heap_block holds its own copy.
            drop(Arc::from_raw(raw_ctx as *const PermTxSlot));
            if heap_block.is_null() {
                return microphone_auth_status();
            }

            let sel = sel_registerName(
                b"requestAccessForMediaType:completionHandler:\0".as_ptr() as *const c_char,
            );
            let f: extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) =
                std::mem::transmute(objc_msgSend as *const ());
            f(cls, sel, AVMediaTypeAudio, heap_block);
            _Block_release(heap_block);

            match rx.recv_timeout(Duration::from_secs(60)) {
                Ok(true) => MicPermission::Granted,
                Ok(false) => {
                    let live = microphone_auth_status();
                    if live == MicPermission::NotDetermined {
                        MicPermission::Denied
                    } else {
                        live
                    }
                }
                Err(_) => microphone_auth_status(),
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod appkit {
    use super::TrayMenuModel;
    use memobaton_desktop_core::platform::TrayAction;
    use std::collections::VecDeque;
    use std::ffi::{c_char, c_void, CString};
    use std::path::PathBuf;
    use std::sync::{Mutex, Once, OnceLock};

    const TAG_TOGGLE_REC: isize = 1;
    const TAG_MODE_LOCAL: isize = 2;
    const TAG_MODE_REMOTE: isize = 3;
    const TAG_OPEN_WEB: isize = 4;
    const TAG_FLUSH_QUEUE: isize = 5;
    const TAG_QUIT: isize = 6;
    const NS_APPLICATION_ACTIVATION_POLICY_REGULAR: isize = 0;
    const NS_APPLICATION_ACTIVATION_POLICY_ACCESSORY: isize = 1;
    const NS_VARIABLE_STATUS_ITEM_LENGTH: f64 = -1.0;
    const NSEVENT_MASK_ANY: usize = usize::MAX;

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct NSPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct NSSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct NSRect {
        origin: NSPoint,
        size: NSSize,
    }

    #[link(name = "AppKit", kind = "framework")]
    extern "C" {}

    #[link(name = "WebKit", kind = "framework")]
    extern "C" {}

    #[link(name = "Foundation", kind = "framework")]
    extern "C" {
        static NSDefaultRunLoopMode: *mut c_void;
    }

    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
        fn objc_allocateClassPair(
            superclass: *mut c_void,
            name: *const c_char,
            extra_bytes: usize,
        ) -> *mut c_void;
        fn objc_registerClassPair(cls: *mut c_void);
        fn class_addMethod(
            cls: *mut c_void,
            name: *mut c_void,
            imp: *const c_void,
            types: *const c_char,
        ) -> bool;
    }

    extern "C" {
        fn pthread_main_np() -> i32;
    }

    fn action_queue() -> &'static Mutex<VecDeque<TrayAction>> {
        static Q: OnceLock<Mutex<VecDeque<TrayAction>>> = OnceLock::new();
        Q.get_or_init(|| Mutex::new(VecDeque::new()))
    }

    pub fn drain_actions() -> Vec<TrayAction> {
        let mut q = action_queue().lock().unwrap();
        q.drain(..).collect()
    }

    pub fn can_init_status_bar() -> bool {
        // AppKit NSStatusBar strictly requires the main thread.
        unsafe { pthread_main_np() == 1 }
    }

    extern "C" fn on_menu_action(_this: *mut c_void, _sel: *mut c_void, sender: *mut c_void) {
        if sender.is_null() {
            return;
        }
        let tag = unsafe { msg_send_0_isize(sender, sel(b"tag\0")) };
        let action = match tag {
            TAG_TOGGLE_REC => Some(TrayAction::ToggleRecording),
            TAG_MODE_LOCAL => Some(TrayAction::SwitchToLocal),
            TAG_MODE_REMOTE => Some(TrayAction::SwitchToRemote),
            TAG_OPEN_WEB => Some(TrayAction::OpenWeb),
            TAG_FLUSH_QUEUE => Some(TrayAction::FlushQueue),
            TAG_QUIT => Some(TrayAction::Quit),
            _ => super::super::shortcut(tag as usize),
        };
        if let Some(a) = action {
            action_queue().lock().unwrap().push_back(a);
        }
    }

    extern "C" fn on_application_reopen(
        _this: *mut c_void,
        _sel: *mut c_void,
        _app: *mut c_void,
        _has_visible_windows: i8,
    ) -> i8 {
        action_queue().lock().unwrap().push_back(TrayAction::ShowPanel);
        1
    }

    extern "C" fn on_application_terminate(
        _this: *mut c_void,
        _sel: *mut c_void,
        _app: *mut c_void,
    ) -> usize {
        action_queue().lock().unwrap().push_back(TrayAction::Quit);
        0 // NSTerminateCancel so Rust event loop shuts down memobaton-server gracefully
    }

    pub fn preferred_language_tag() -> Option<String> {
        unsafe {
            let pool_cls = cls(b"NSAutoreleasePool\0");
            let pool = if !pool_cls.is_null() {
                msg_send_0_ptr(msg_send_0_ptr(pool_cls, sel(b"alloc\0")), sel(b"init\0"))
            } else {
                std::ptr::null_mut()
            };
            let result = (|| {
                let locale_cls = cls(b"NSLocale\0");
                if locale_cls.is_null() {
                    return None;
                }
                let langs = msg_send_0_ptr(locale_cls, sel(b"preferredLanguages\0"));
                if langs.is_null() {
                    return None;
                }
                let first = msg_send_0_ptr(langs, sel(b"firstObject\0"));
                if first.is_null() {
                    return None;
                }
                let cstr = msg_send_0_ptr(first, sel(b"UTF8String\0")) as *const c_char;
                if cstr.is_null() {
                    return None;
                }
                std::ffi::CStr::from_ptr(cstr)
                    .to_str()
                    .ok()
                    .map(ToString::to_string)
            })();
            if !pool.is_null() {
                msg_send_0_ptr(pool, sel(b"drain\0"));
            }
            result
        }
    }

    #[cfg(test)]
    pub(crate) fn verify_delegate_selectors_for_test() -> bool {
        unsafe {
            let pool_cls = cls(b"NSAutoreleasePool\0");
            let pool = if !pool_cls.is_null() {
                msg_send_0_ptr(msg_send_0_ptr(pool_cls, sel(b"alloc\0")), sel(b"init\0"))
            } else {
                std::ptr::null_mut()
            };
            let target_cls = ensure_target_class();
            let target = msg_send_0_ptr(msg_send_0_ptr(target_cls, sel(b"alloc\0")), sel(b"init\0"));
            let reopen_sel = sel(b"applicationShouldHandleReopen:hasVisibleWindows:\0");
            let terminate_sel = sel(b"applicationShouldTerminate:\0");
            let responds_reopen =
                msg_send_1_ptr_i8(target, sel(b"respondsToSelector:\0"), reopen_sel) != 0;
            let responds_term =
                msg_send_1_ptr_i8(target, sel(b"respondsToSelector:\0"), terminate_sel) != 0;
            let _ = drain_actions();
            let ret = on_application_reopen(target, reopen_sel, std::ptr::null_mut(), 0);
            let actions = drain_actions();
            msg_send_0_ptr(target, sel(b"release\0"));
            if !pool.is_null() {
                msg_send_0_ptr(pool, sel(b"drain\0"));
            }
            responds_reopen
                && responds_term
                && ret == 1
                && actions == vec![TrayAction::ShowPanel]
        }
    }

    unsafe fn sel(name: &[u8]) -> *mut c_void {
        sel_registerName(name.as_ptr() as *const c_char)
    }

    unsafe fn cls(name: &[u8]) -> *mut c_void {
        objc_getClass(name.as_ptr() as *const c_char)
    }

    unsafe fn msg_send_0_ptr(obj: *mut c_void, s: *mut c_void) -> *mut c_void {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        f(obj, s)
    }

    unsafe fn msg_send_0_isize(obj: *mut c_void, s: *mut c_void) -> isize {
        let f: extern "C" fn(*mut c_void, *mut c_void) -> isize =
            std::mem::transmute(objc_msgSend as *const ());
        f(obj, s)
    }

    unsafe fn msg_send_1_ptr(obj: *mut c_void, s: *mut c_void, a1: *mut c_void) -> *mut c_void {
        let f: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        f(obj, s, a1)
    }

    #[cfg(test)]
    unsafe fn msg_send_1_ptr_i8(obj: *mut c_void, s: *mut c_void, a1: *mut c_void) -> i8 {
        let f: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i8 =
            std::mem::transmute(objc_msgSend as *const ());
        f(obj, s, a1)
    }

    unsafe fn msg_send_1_void(obj: *mut c_void, s: *mut c_void, a1: *mut c_void) {
        let f: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) =
            std::mem::transmute(objc_msgSend as *const ());
        f(obj, s, a1)
    }

    unsafe fn msg_send_1_isize(obj: *mut c_void, s: *mut c_void, a1: isize) {
        let f: extern "C" fn(*mut c_void, *mut c_void, isize) =
            std::mem::transmute(objc_msgSend as *const ());
        f(obj, s, a1)
    }

    unsafe fn msg_send_1_bool(obj: *mut c_void, s: *mut c_void, a1: bool) {
        let f: extern "C" fn(*mut c_void, *mut c_void, bool) =
            std::mem::transmute(objc_msgSend as *const ());
        f(obj, s, a1)
    }

    unsafe fn msg_send_1_f64_ptr(obj: *mut c_void, s: *mut c_void, a1: f64) -> *mut c_void {
        let f: extern "C" fn(*mut c_void, *mut c_void, f64) -> *mut c_void =
            std::mem::transmute(objc_msgSend as *const ());
        f(obj, s, a1)
    }

    unsafe fn msg_send_0_void(obj: *mut c_void, s: *mut c_void) {
        let f: extern "C" fn(*mut c_void, *mut c_void) =
            std::mem::transmute(objc_msgSend as *const ());
        f(obj, s);
    }

    unsafe fn msg_send_1_size_void(obj: *mut c_void, s: *mut c_void, a1: NSSize) {
        let f: extern "C" fn(*mut c_void, *mut c_void, NSSize) =
            std::mem::transmute(objc_msgSend as *const ());
        f(obj, s, a1);
    }

    static mut PANEL_WINDOW: *mut c_void = std::ptr::null_mut();
    static mut PANEL_WEBVIEW: *mut c_void = std::ptr::null_mut();
    static mut PANEL_DELEGATE: *mut c_void = std::ptr::null_mut();
    static mut PANEL_URL: Option<String> = None;

    extern "C" fn on_panel_should_close(
        _this: *mut c_void,
        _sel: *mut c_void,
        sender: *mut c_void,
    ) -> i8 {
        if !sender.is_null() {
            unsafe {
                msg_send_1_void(sender, sel(b"orderOut:\0"), std::ptr::null_mut());
            }
        }
        0 // NO: hide window instead of closing/deallocating; keep Dock icon visible
    }

    fn ensure_panel_delegate_class() -> *mut c_void {
        static INIT: Once = Once::new();
        static mut CLS: *mut c_void = std::ptr::null_mut();
        INIT.call_once(|| unsafe {
            let existing = cls(b"MemoBatonPanelDelegate\0");
            if !existing.is_null() {
                CLS = existing;
                return;
            }
            let super_cls = cls(b"NSObject\0");
            let new_cls = objc_allocateClassPair(
                super_cls,
                b"MemoBatonPanelDelegate\0".as_ptr() as *const c_char,
                0,
            );
            if !new_cls.is_null() {
                class_addMethod(
                    new_cls,
                    sel(b"windowShouldClose:\0"),
                    on_panel_should_close as *const c_void,
                    b"c@:@\0".as_ptr() as *const c_char,
                );
                objc_registerClassPair(new_cls);
                CLS = new_cls;
            }
        });
        unsafe { CLS }
    }

    unsafe fn ensure_edit_menu(app: *mut c_void) {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            let menu_cls = cls(b"NSMenu\0");
            let item_cls = cls(b"NSMenuItem\0");
            if menu_cls.is_null() || item_cls.is_null() {
                return;
            }
            let init_item: extern "C" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *mut c_void,
                *mut c_void,
            ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
            let set_mod_mask: extern "C" fn(*mut c_void, *mut c_void, usize) =
                std::mem::transmute(objc_msgSend as *const ());
            const NS_EVENT_MODIFIER_FLAG_COMMAND: usize = 1 << 20;

            let main_menu =
                msg_send_0_ptr(msg_send_0_ptr(menu_cls, sel(b"alloc\0")), sel(b"init\0"));

            let app_item = init_item(
                msg_send_0_ptr(item_cls, sel(b"alloc\0")),
                sel(b"initWithTitle:action:keyEquivalent:\0"),
                ns_string("MemoBaton"),
                std::ptr::null_mut(),
                ns_string(""),
            );
            let app_menu = msg_send_1_ptr(
                msg_send_0_ptr(menu_cls, sel(b"alloc\0")),
                sel(b"initWithTitle:\0"),
                ns_string("MemoBaton"),
            );
            for (title, action, key) in [
                ("Close Window", b"performClose:\0".as_slice(), "w"),
                ("Quit MemoBaton", b"terminate:\0".as_slice(), "q"),
            ] {
                let it = init_item(
                    msg_send_0_ptr(item_cls, sel(b"alloc\0")),
                    sel(b"initWithTitle:action:keyEquivalent:\0"),
                    ns_string(title),
                    sel(action),
                    ns_string(key),
                );
                if !it.is_null() {
                    set_mod_mask(
                        it,
                        sel(b"setKeyEquivalentModifierMask:\0"),
                        NS_EVENT_MODIFIER_FLAG_COMMAND,
                    );
                    msg_send_1_void(app_menu, sel(b"addItem:\0"), it);
                    msg_send_0_ptr(it, sel(b"release\0"));
                }
            }
            msg_send_1_void(app_item, sel(b"setSubmenu:\0"), app_menu);
            msg_send_1_void(main_menu, sel(b"addItem:\0"), app_item);
            msg_send_0_ptr(app_menu, sel(b"release\0"));
            msg_send_0_ptr(app_item, sel(b"release\0"));

            let edit_item = init_item(
                msg_send_0_ptr(item_cls, sel(b"alloc\0")),
                sel(b"initWithTitle:action:keyEquivalent:\0"),
                ns_string("Edit"),
                std::ptr::null_mut(),
                ns_string(""),
            );
            let edit_menu = msg_send_1_ptr(
                msg_send_0_ptr(menu_cls, sel(b"alloc\0")),
                sel(b"initWithTitle:\0"),
                ns_string("Edit"),
            );
            for (title, action, key) in [
                ("Undo", b"undo:\0".as_slice(), "z"),
                ("Cut", b"cut:\0".as_slice(), "x"),
                ("Copy", b"copy:\0".as_slice(), "c"),
                ("Paste", b"paste:\0".as_slice(), "v"),
                ("Select All", b"selectAll:\0".as_slice(), "a"),
            ] {
                let it = init_item(
                    msg_send_0_ptr(item_cls, sel(b"alloc\0")),
                    sel(b"initWithTitle:action:keyEquivalent:\0"),
                    ns_string(title),
                    sel(action),
                    ns_string(key),
                );
                if !it.is_null() {
                    set_mod_mask(
                        it,
                        sel(b"setKeyEquivalentModifierMask:\0"),
                        NS_EVENT_MODIFIER_FLAG_COMMAND,
                    );
                    msg_send_1_void(edit_menu, sel(b"addItem:\0"), it);
                    msg_send_0_ptr(it, sel(b"release\0"));
                }
            }
            msg_send_1_void(edit_item, sel(b"setSubmenu:\0"), edit_menu);
            msg_send_1_void(main_menu, sel(b"addItem:\0"), edit_item);
            msg_send_1_void(app, sel(b"setMainMenu:\0"), main_menu);
            msg_send_0_ptr(edit_menu, sel(b"release\0"));
            msg_send_0_ptr(edit_item, sel(b"release\0"));
            msg_send_0_ptr(main_menu, sel(b"release\0"));
        });
    }

    unsafe fn load_webview_url(webview: *mut c_void, url: &str) {
        let nsurl_cls = cls(b"NSURL\0");
        let nsreq_cls = cls(b"NSURLRequest\0");
        if nsurl_cls.is_null() || nsreq_cls.is_null() || webview.is_null() {
            return;
        }
        let nsurl = msg_send_1_ptr(nsurl_cls, sel(b"URLWithString:\0"), ns_string(url));
        if nsurl.is_null() {
            return;
        }
        let req = msg_send_1_ptr(nsreq_cls, sel(b"requestWithURL:\0"), nsurl);
        if !req.is_null() {
            msg_send_1_void(webview, sel(b"loadRequest:\0"), req);
        }
    }

    pub fn show_panel_window(url: &str) -> Result<(), String> {
        if !can_init_status_bar() {
            return Err("WKWebView panel requires main thread".into());
        }
        unsafe {
            let pool_cls = cls(b"NSAutoreleasePool\0");
            let pool = if !pool_cls.is_null() {
                msg_send_0_ptr(msg_send_0_ptr(pool_cls, sel(b"alloc\0")), sel(b"init\0"))
            } else {
                std::ptr::null_mut()
            };

            let result = (|| {
                let ns_app_cls = cls(b"NSApplication\0");
                let win_cls = cls(b"NSWindow\0");
                let wv_cls = cls(b"WKWebView\0");
                let cfg_cls = cls(b"WKWebViewConfiguration\0");
                if ns_app_cls.is_null() || win_cls.is_null() || wv_cls.is_null() || cfg_cls.is_null() {
                    return Err("AppKit or WebKit framework classes unavailable".into());
                }
                let app = msg_send_0_ptr(ns_app_cls, sel(b"sharedApplication\0"));
                ensure_edit_menu(app);

                if PANEL_WINDOW.is_null() {
                    let frame = NSRect {
                        origin: NSPoint { x: 0.0, y: 0.0 },
                        size: NSSize {
                            width: 390.0,
                            height: 620.0,
                        },
                    };
                    let init_win: extern "C" fn(
                        *mut c_void,
                        *mut c_void,
                        NSRect,
                        usize,
                        usize,
                        bool,
                    ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
                    // Titled (1) | Closable (2) | Miniaturizable (4) = 7, NSBackingStoreBuffered = 2
                    let win = init_win(
                        msg_send_0_ptr(win_cls, sel(b"alloc\0")),
                        sel(b"initWithContentRect:styleMask:backing:defer:\0"),
                        frame,
                        7,
                        2,
                        false,
                    );
                    if win.is_null() {
                        return Err("NSWindow creation failed".into());
                    }
                    msg_send_1_void(win, sel(b"setTitle:\0"), ns_string("续记 MemoBaton"));
                    msg_send_1_bool(win, sel(b"setReleasedWhenClosed:\0"), false);

                    let del_cls = ensure_panel_delegate_class();
                    let del = msg_send_0_ptr(msg_send_0_ptr(del_cls, sel(b"alloc\0")), sel(b"init\0"));
                    msg_send_1_void(win, sel(b"setDelegate:\0"), del);
                    PANEL_DELEGATE = del;

                    let cfg = msg_send_0_ptr(msg_send_0_ptr(cfg_cls, sel(b"alloc\0")), sel(b"init\0"));
                    let init_wv: extern "C" fn(
                        *mut c_void,
                        *mut c_void,
                        NSRect,
                        *mut c_void,
                    ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
                    let wv = init_wv(
                        msg_send_0_ptr(wv_cls, sel(b"alloc\0")),
                        sel(b"initWithFrame:configuration:\0"),
                        frame,
                        cfg,
                    );
                    msg_send_0_ptr(cfg, sel(b"release\0"));
                    if wv.is_null() {
                        msg_send_0_ptr(win, sel(b"release\0"));
                        return Err("WKWebView creation failed".into());
                    }
                    let set_mask: extern "C" fn(*mut c_void, *mut c_void, usize) =
                        std::mem::transmute(objc_msgSend as *const ());
                    set_mask(wv, sel(b"setAutoresizingMask:\0"), 2 | 16);
                    msg_send_1_void(win, sel(b"setContentView:\0"), wv);
                    msg_send_0_void(win, sel(b"center\0"));

                    PANEL_WINDOW = win;
                    PANEL_WEBVIEW = wv;
                }

                let same_url = std::ptr::addr_of!(PANEL_URL)
                    .as_ref()
                    .and_then(|o| o.as_deref())
                    == Some(url);
                if !same_url {
                    load_webview_url(PANEL_WEBVIEW, url);
                    PANEL_URL = Some(url.to_string());
                }

                msg_send_1_isize(
                    app,
                    sel(b"setActivationPolicy:\0"),
                    NS_APPLICATION_ACTIVATION_POLICY_REGULAR,
                );
                msg_send_1_bool(app, sel(b"activateIgnoringOtherApps:\0"), true);
                msg_send_1_void(
                    PANEL_WINDOW,
                    sel(b"makeKeyAndOrderFront:\0"),
                    std::ptr::null_mut(),
                );
                msg_send_0_void(PANEL_WINDOW, sel(b"orderFrontRegardless\0"));
                Ok(())
            })();

            if !pool.is_null() {
                msg_send_0_ptr(pool, sel(b"drain\0"));
            }
            result
        }
    }

    pub fn close_panel_window() {
        if !can_init_status_bar() {
            return;
        }
        unsafe {
            if !PANEL_WINDOW.is_null() {
                msg_send_1_void(PANEL_WINDOW, sel(b"setDelegate:\0"), std::ptr::null_mut());
                msg_send_0_void(PANEL_WINDOW, sel(b"close\0"));
                msg_send_0_ptr(PANEL_WINDOW, sel(b"release\0"));
                PANEL_WINDOW = std::ptr::null_mut();
            }
            if !PANEL_WEBVIEW.is_null() {
                msg_send_0_ptr(PANEL_WEBVIEW, sel(b"release\0"));
                PANEL_WEBVIEW = std::ptr::null_mut();
            }
            if !PANEL_DELEGATE.is_null() {
                msg_send_0_ptr(PANEL_DELEGATE, sel(b"release\0"));
                PANEL_DELEGATE = std::ptr::null_mut();
            }
            PANEL_URL = None;
        }
    }

    unsafe fn ns_string(text: &str) -> *mut c_void {
        let c = CString::new(text).unwrap_or_else(|_| CString::new("").unwrap());
        let ns_str_cls = cls(b"NSString\0");
        msg_send_1_ptr(
            ns_str_cls,
            sel(b"stringWithUTF8String:\0"),
            c.as_ptr() as *mut c_void,
        )
    }

    fn locate_tray_icon() -> Option<PathBuf> {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                for cand in [
                    dir.join("../Resources/tray-template.png"),
                    dir.join("tray-template.png"),
                    dir.join("assets/tray-template.png"),
                ] {
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
        for rel in [
            "assets/tray-template.png",
            "rust/desktop/assets/tray-template.png",
            "../../assets/tray-template.png",
        ] {
            let p = PathBuf::from(rel);
            if p.is_file() {
                return Some(p);
            }
        }
        None
    }

    fn ensure_target_class() -> *mut c_void {
        static INIT: Once = Once::new();
        static mut TARGET_CLS: *mut c_void = std::ptr::null_mut();
        INIT.call_once(|| unsafe {
            let existing = cls(b"MemoBatonTrayTarget\0");
            if !existing.is_null() {
                TARGET_CLS = existing;
                return;
            }
            let super_cls = cls(b"NSObject\0");
            let new_cls = objc_allocateClassPair(
                super_cls,
                b"MemoBatonTrayTarget\0".as_ptr() as *const c_char,
                0,
            );
            if !new_cls.is_null() {
                class_addMethod(
                    new_cls,
                    sel(b"onMenuAction:\0"),
                    on_menu_action as *const c_void,
                    b"v@:@\0".as_ptr() as *const c_char,
                );
                class_addMethod(
                    new_cls,
                    sel(b"applicationShouldHandleReopen:hasVisibleWindows:\0"),
                    on_application_reopen as *const c_void,
                    b"c@:@c\0".as_ptr() as *const c_char,
                );
                class_addMethod(
                    new_cls,
                    sel(b"applicationShouldTerminate:\0"),
                    on_application_terminate as *const c_void,
                    b"Q@:@\0".as_ptr() as *const c_char,
                );
                objc_registerClassPair(new_cls);
                TARGET_CLS = new_cls;
            }
        });
        unsafe { TARGET_CLS }
    }

    pub struct StatusBarHandle {
        status_item: *mut c_void,
        button: *mut c_void,
        target: *mut c_void,
        has_icon: bool,
    }

    // Safety: Guarded by Mutex inside MacOsTrayAdapter and only invoked from main thread
    // when active (Drop checks pthread_main_np).
    unsafe impl Send for StatusBarHandle {}

    impl StatusBarHandle {
        pub fn create() -> Result<Self, String> {
            if !can_init_status_bar() {
                return Err("NSStatusBar requires main thread".into());
            }
            unsafe {
                let pool_cls = cls(b"NSAutoreleasePool\0");
                let pool = if !pool_cls.is_null() {
                    msg_send_0_ptr(msg_send_0_ptr(pool_cls, sel(b"alloc\0")), sel(b"init\0"))
                } else {
                    std::ptr::null_mut()
                };

                let result = (|| {
                    let ns_app_cls = cls(b"NSApplication\0");
                    let ns_status_bar_cls = cls(b"NSStatusBar\0");
                    if ns_app_cls.is_null() || ns_status_bar_cls.is_null() {
                        return Err("AppKit classes unavailable".into());
                    }
                    let app = msg_send_0_ptr(ns_app_cls, sel(b"sharedApplication\0"));
                    if app.is_null() {
                        return Err("NSApplication sharedApplication returned nil".into());
                    }
                    msg_send_1_isize(
                        app,
                        sel(b"setActivationPolicy:\0"),
                        NS_APPLICATION_ACTIVATION_POLICY_REGULAR,
                    );
                    let target_cls = ensure_target_class();
                    let target =
                        msg_send_0_ptr(msg_send_0_ptr(target_cls, sel(b"alloc\0")), sel(b"init\0"));
                    msg_send_1_void(app, sel(b"setDelegate:\0"), target);
                    ensure_edit_menu(app);
                    msg_send_0_void(app, sel(b"finishLaunching\0"));

                    let bar = msg_send_0_ptr(ns_status_bar_cls, sel(b"systemStatusBar\0"));
                    if bar.is_null() {
                        return Err("systemStatusBar returned nil".into());
                    }
                    let item = msg_send_1_f64_ptr(
                        bar,
                        sel(b"statusItemWithLength:\0"),
                        NS_VARIABLE_STATUS_ITEM_LENGTH,
                    );
                    if item.is_null() {
                        return Err("statusItemWithLength returned nil".into());
                    }
                    let _ = msg_send_0_ptr(item, sel(b"retain\0"));
                    let button = msg_send_0_ptr(item, sel(b"button\0"));
                    let mut has_icon = false;
                    if !button.is_null() {
                        if let Some(icon_path) = locate_tray_icon() {
                            let img_cls = cls(b"NSImage\0");
                            if !img_cls.is_null() {
                                let alloc = msg_send_0_ptr(img_cls, sel(b"alloc\0"));
                                let path_str = icon_path.display().to_string();
                                let img = msg_send_1_ptr(
                                    alloc,
                                    sel(b"initWithContentsOfFile:\0"),
                                    ns_string(&path_str),
                                );
                                if !img.is_null() {
                                    msg_send_1_size_void(
                                        img,
                                        sel(b"setSize:\0"),
                                        NSSize {
                                            width: 18.0,
                                            height: 18.0,
                                        },
                                    );
                                    msg_send_1_bool(img, sel(b"setTemplate:\0"), true);
                                    msg_send_1_void(button, sel(b"setImage:\0"), img);
                                    msg_send_1_void(button, sel(b"setTitle:\0"), ns_string(""));
                                    msg_send_0_ptr(img, sel(b"release\0"));
                                    has_icon = true;
                                }
                            }
                        }
                        if !has_icon {
                            msg_send_1_void(button, sel(b"setTitle:\0"), ns_string("M"));
                        }
                    }

                    Ok(Self {
                        status_item: item,
                        button,
                        target,
                        has_icon,
                    })
                })();

                if !pool.is_null() {
                    msg_send_0_ptr(pool, sel(b"drain\0"));
                }
                result
            }
        }

        pub fn apply(&self, model: &TrayMenuModel) {
            if !can_init_status_bar() {
                return;
            }
            unsafe {
                let pool_cls = cls(b"NSAutoreleasePool\0");
                let pool = if !pool_cls.is_null() {
                    msg_send_0_ptr(msg_send_0_ptr(pool_cls, sel(b"alloc\0")), sel(b"init\0"))
                } else {
                    std::ptr::null_mut()
                };

                if !self.button.is_null() {
                    let display_title = if self.has_icon {
                        match model.status_title.as_str() {
                            "M!" => "!",
                            "M●" => "●",
                            _ => "",
                        }
                    } else {
                        model.status_title.as_str()
                    };
                    msg_send_1_void(self.button, sel(b"setTitle:\0"), ns_string(display_title));
                    msg_send_1_void(self.button, sel(b"setToolTip:\0"), ns_string(&model.tooltip));
                }

                let menu_cls = cls(b"NSMenu\0");
                let menu = msg_send_0_ptr(msg_send_0_ptr(menu_cls, sel(b"alloc\0")), sel(b"init\0"));
                if menu.is_null() {
                    if !pool.is_null() {
                        msg_send_0_ptr(pool, sel(b"drain\0"));
                    }
                    return;
                }

                let add_item = |title: &str, tag: isize, enabled: bool| {
                    let item_cls = cls(b"NSMenuItem\0");
                    let init_fn: extern "C" fn(
                        *mut c_void,
                        *mut c_void,
                        *mut c_void,
                        *mut c_void,
                        *mut c_void,
                    ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
                    let alloc = msg_send_0_ptr(item_cls, sel(b"alloc\0"));
                    let action_sel = if enabled {
                        sel(b"onMenuAction:\0")
                    } else {
                        std::ptr::null_mut()
                    };
                    let item = init_fn(
                        alloc,
                        sel(b"initWithTitle:action:keyEquivalent:\0"),
                        ns_string(title),
                        action_sel,
                        ns_string(""),
                    );
                    if !item.is_null() {
                        if enabled {
                            msg_send_1_void(item, sel(b"setTarget:\0"), self.target);
                            msg_send_1_isize(item, sel(b"setTag:\0"), tag);
                        } else {
                            msg_send_1_bool(item, sel(b"setEnabled:\0"), false);
                        }
                        msg_send_1_void(menu, sel(b"addItem:\0"), item);
                        msg_send_0_ptr(item, sel(b"release\0"));
                    }
                };

                let add_separator = || {
                    let sep = msg_send_0_ptr(cls(b"NSMenuItem\0"), sel(b"separatorItem\0"));
                    if !sep.is_null() {
                        msg_send_1_void(menu, sel(b"addItem:\0"), sep);
                    }
                };

                add_item(&model.summary_line, 0, false);
                add_separator();
                add_item(&model.toggle_recording_label, TAG_TOGGLE_REC, true);
                for &(id, label) in &model.shortcuts { add_item(label, id as isize, true); }
                add_separator();
                add_item(&model.mode_local_label, TAG_MODE_LOCAL, true);
                add_item(&model.mode_remote_label, TAG_MODE_REMOTE, true);
                add_separator();
                add_item(&model.open_web_label, TAG_OPEN_WEB, true);
                add_item(&model.flush_queue_label, TAG_FLUSH_QUEUE, model.can_flush);
                add_separator();
                add_item(&model.quit_label, TAG_QUIT, true);

                msg_send_1_void(self.status_item, sel(b"setMenu:\0"), menu);
                msg_send_0_ptr(menu, sel(b"release\0"));

                if !pool.is_null() {
                    msg_send_0_ptr(pool, sel(b"drain\0"));
                }
            }
        }
    }

    impl Drop for StatusBarHandle {
        fn drop(&mut self) {
            if !can_init_status_bar() {
                return;
            }
            unsafe {
                close_panel_window();
                let bar = msg_send_0_ptr(cls(b"NSStatusBar\0"), sel(b"systemStatusBar\0"));
                if !bar.is_null() && !self.status_item.is_null() {
                    msg_send_1_void(bar, sel(b"removeStatusItem:\0"), self.status_item);
                }
                if !self.status_item.is_null() {
                    msg_send_0_ptr(self.status_item, sel(b"release\0"));
                    self.status_item = std::ptr::null_mut();
                }
                if !self.target.is_null() {
                    let ns_app_cls = cls(b"NSApplication\0");
                    if !ns_app_cls.is_null() {
                        let app = msg_send_0_ptr(ns_app_cls, sel(b"sharedApplication\0"));
                        if !app.is_null() {
                            msg_send_1_void(app, sel(b"setDelegate:\0"), std::ptr::null_mut());
                        }
                    }
                    msg_send_0_ptr(self.target, sel(b"release\0"));
                    self.target = std::ptr::null_mut();
                }
            }
        }
    }

    pub fn pump_events_once() {
        if !can_init_status_bar() {
            return;
        }
        unsafe {
            let ns_app_cls = cls(b"NSApplication\0");
            let ns_date_cls = cls(b"NSDate\0");
            if ns_app_cls.is_null() || ns_date_cls.is_null() {
                return;
            }
            let app = msg_send_0_ptr(ns_app_cls, sel(b"sharedApplication\0"));
            if app.is_null() {
                return;
            }
            let pool_cls = cls(b"NSAutoreleasePool\0");
            let pool = if !pool_cls.is_null() {
                msg_send_0_ptr(msg_send_0_ptr(pool_cls, sel(b"alloc\0")), sel(b"init\0"))
            } else {
                std::ptr::null_mut()
            };

            let next_event_fn: extern "C" fn(
                *mut c_void,
                *mut c_void,
                usize,
                *mut c_void,
                *mut c_void,
                i8,
            ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
            let next_sel = sel(b"nextEventMatchingMask:untilDate:inMode:dequeue:\0");
            let date_sel = sel(b"dateWithTimeIntervalSinceNow:\0");
            let send_sel = sel(b"sendEvent:\0");
            let update_sel = sel(b"updateWindows\0");

            let mut timeout = 0.02f64;
            for _ in 0..32 {
                let until_date = msg_send_1_f64_ptr(ns_date_cls, date_sel, timeout);
                timeout = 0.0;
                let event = next_event_fn(
                    app,
                    next_sel,
                    NSEVENT_MASK_ANY,
                    until_date,
                    NSDefaultRunLoopMode,
                    1,
                );
                if event.is_null() {
                    break;
                }
                msg_send_1_void(app, send_sel, event);
                msg_send_0_void(app, update_sel);
            }

            if !pool.is_null() {
                msg_send_0_ptr(pool, sel(b"drain\0"));
            }
        }
    }
}
