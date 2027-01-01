//! Windows native adapters (Credential Manager, HKCU Run autostart, ConsentStore microphone
//! permissions, real `cpal` WASAPI capture, `Shell_NotifyIconW` system tray, `ShellExecuteW`).
//!
//! IMPORTANT: Compiling or unit-testing platform-agnostic helpers on macOS does NOT substitute
//! for real Windows hardware acceptance (credential manager persistence, WASAPI device switching,
//! sleep/resume recovery, taskbar tray, installer/reinstall data retention).

use memobaton_desktop_core::audio::{AudioCaptureSource, AudioError, CapturedFrame};
use memobaton_desktop_core::capture::CpalCaptureSource;
use memobaton_desktop_core::platform::{
    AutostartAdapter, DeviceEvent, DeviceMonitor, MicPermission, PermissionsAdapter,
    PlatformError, SecretStore, TrayAction, TrayAdapter, TrayMenuState,
};
use std::path::Path;
use std::sync::Mutex;

pub const RUN_REGISTRY_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE_NAME: &str = "MemoBatonDesktop";
pub const LEGACY_RUN_VALUE_NAME: &str = "MemophinDesktop";
pub const DEFAULT_CRED_NAMESPACE: &str = "MemoBatonDesktop";
pub const LEGACY_CRED_NAMESPACE: &str = "MemophinDesktop";
pub const CONSENT_STORE_MIC_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
pub const CONSENT_STORE_MIC_NONPACKAGED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone\NonPackaged";

pub fn preferred_language_tag() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        return win32::preferred_language_tag();
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// Format the HKCU Run registry command line cleanly (unit-testable on any OS).
pub fn build_run_command(executable: &Path, args: &[&str]) -> String {
    let mut parts = Vec::with_capacity(args.len() + 1);
    let exe = executable.display().to_string();
    parts.push(format!("\"{exe}\""));
    for arg in args {
        if arg.contains(' ') {
            parts.push(format!("\"{arg}\""));
        } else {
            parts.push((*arg).to_string());
        }
    }
    parts.join(" ")
}

/// Format a Windows Credential Manager target name cleanly (unit-testable on any OS).
pub fn credential_target_name(namespace: &str, key: &str) -> String {
    format!("{namespace}:{key}")
}

/// Parse Windows `CapabilityAccessManager\ConsentStore\microphone` `"Value"` string
/// (unit-testable on any OS). Only explicit `"Deny"` blocks Win32 desktop recording.
pub fn parse_consent_store_value(raw: &str) -> MicPermission {
    if raw.trim().eq_ignore_ascii_case("deny") {
        MicPermission::Denied
    } else {
        MicPermission::Granted
    }
}

/// Encode a tray tooltip string into a null-terminated UTF-16 `[u16; 128]` buffer matching
/// `NOTIFYICONDATAW::szTip` (unit-testable on any OS, never splits UTF-16 surrogate pairs).
pub fn encode_notify_tip(tooltip: &str) -> [u16; 128] {
    let mut buf = [0u16; 128];
    let mut idx = 0usize;
    for ch in tooltip.chars() {
        let mut tmp = [0u16; 2];
        let units = ch.encode_utf16(&mut tmp);
        if idx + units.len() > 127 {
            break;
        }
        for &u in units.iter() {
            buf[idx] = u;
            idx += 1;
        }
    }
    buf
}

pub fn show_panel_window(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        return win32::show_panel_window(url);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = url;
        Err("Windows panel window unavailable".into())
    }
}

/// Windows Credential Manager store (direct Win32 `advapi32` FFI — zero PowerShell dependency).
/// Writes to primary namespace, falls back to legacy namespace on reads.
pub struct WindowsCredentialStore {
    namespace: String,
    legacy_namespace: Option<String>,
}

impl WindowsCredentialStore {
    pub fn new(namespace: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
            legacy_namespace: None,
        }
    }

    pub fn with_legacy(namespace: impl Into<String>, legacy_namespace: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
            legacy_namespace: Some(legacy_namespace.into()),
        }
    }
}

impl SecretStore for WindowsCredentialStore {
    fn get(&self, key: &str) -> Result<Option<String>, PlatformError> {
        let target = credential_target_name(&self.namespace, key);
        #[cfg(target_os = "windows")]
        {
            if let Some(val) = win32::cred_read(&target)? {
                return Ok(Some(val));
            }
            if let Some(ref legacy) = self.legacy_namespace {
                if legacy != &self.namespace {
                    let legacy_target = credential_target_name(legacy, key);
                    return win32::cred_read(&legacy_target);
                }
            }
            return Ok(None);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (target, &self.legacy_namespace);
            Err(PlatformError::SecretStore(
                "Windows Credential Manager is only available on Windows".into(),
            ))
        }
    }

    fn set(&self, key: &str, secret: &str) -> Result<(), PlatformError> {
        let target = credential_target_name(&self.namespace, key);
        #[cfg(target_os = "windows")]
        {
            return win32::cred_write(&target, secret);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (target, &self.legacy_namespace, secret);
            Err(PlatformError::SecretStore(
                "Windows Credential Manager is only available on Windows".into(),
            ))
        }
    }

    fn delete(&self, key: &str) -> Result<(), PlatformError> {
        let target = credential_target_name(&self.namespace, key);
        #[cfg(target_os = "windows")]
        {
            win32::cred_delete(&target)?;
            if let Some(ref legacy) = self.legacy_namespace {
                if legacy != &self.namespace {
                    let legacy_target = credential_target_name(legacy, key);
                    let _ = win32::cred_delete(&legacy_target);
                }
            }
            return Ok(());
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (target, &self.legacy_namespace);
            Ok(())
        }
    }
}

/// Windows HKCU Run autostart adapter (PowerShell-free Win32 `RegSetValueExW` / `RegDeleteValueW`).
pub struct WindowsRunAutostart {
    value_name: String,
    legacy_value_name: Option<String>,
    command: String,
}

impl WindowsRunAutostart {
    pub fn new(value_name: impl Into<String>, executable: &Path) -> Self {
        Self {
            value_name: value_name.into(),
            legacy_value_name: None,
            command: build_run_command(executable, &["start"]),
        }
    }

    pub fn with_legacy_value(mut self, legacy_value_name: impl Into<String>) -> Self {
        self.legacy_value_name = Some(legacy_value_name.into());
        self
    }

    pub fn for_profile(suffix: &str, args: &[String]) -> Self {
        let exe = std::env::current_exe()
            .unwrap_or_else(|_| Path::new("memobaton-desktop.exe").to_path_buf());
        let mut item = Self::new(format!("{RUN_VALUE_NAME}{suffix}"), &exe);
        item.command = build_run_command(&exe, &args.iter().map(String::as_str).collect::<Vec<_>>());
        item
    }
}

impl AutostartAdapter for WindowsRunAutostart {
    fn is_enabled(&self) -> Result<bool, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            return win32::run_key_exists(&self.value_name);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (&self.value_name, &self.legacy_value_name, &self.command);
            Ok(false)
        }
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            if let Some(ref legacy) = self.legacy_value_name {
                if legacy != &self.value_name {
                    let _ = win32::run_key_delete(legacy);
                }
            }
            return if enabled {
                win32::run_key_set(&self.value_name, &self.command)
            } else {
                win32::run_key_delete(&self.value_name)
            };
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (enabled, &self.value_name, &self.legacy_value_name, &self.command);
            Err(PlatformError::Autostart(
                "Windows registry autostart is only available on Windows".into(),
            ))
        }
    }
}

/// Windows system tray status adapter backed by `Shell_NotifyIconW`.
pub struct WindowsTrayAdapter {
    last: Mutex<Option<TrayMenuState>>,
    #[cfg(target_os = "windows")]
    native: Mutex<Option<win32::TrayWindowHandle>>,
    headless: bool,
}

impl Default for WindowsTrayAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsTrayAdapter {
    pub fn new() -> Self {
        Self::with_mode(true)
    }

    pub fn with_mode(headless: bool) -> Self {
        #[cfg(target_os = "windows")]
        let native = if !headless {
            match win32::TrayWindowHandle::spawn() {
                Ok(h) => {
                    tracing::info!("Windows Shell_NotifyIconW tray initialized");
                    Some(h)
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Windows tray unavailable; running headless");
                    None
                }
            }
        } else {
            None
        };
        Self {
            last: Mutex::new(None),
            #[cfg(target_os = "windows")]
            native: Mutex::new(native),
            headless,
        }
    }
}

impl TrayAdapter for WindowsTrayAdapter {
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
        tracing::debug!(tooltip = %state.tooltip, pending = state.pending_uploads, "windows tray updated");
        #[cfg(target_os = "windows")]
        if let Some(handle) = self.native.lock().unwrap().as_ref() {
            handle.update(state);
        }
        let _ = self.headless;
        Ok(())
    }

    fn poll_actions(&self) -> Vec<TrayAction> {
        #[cfg(target_os = "windows")]
        {
            if let Some(handle) = self.native.lock().unwrap().as_ref() {
                return handle.drain_actions();
            }
        }
        Vec::new()
    }

    fn shutdown(&self) {
        #[cfg(target_os = "windows")]
        {
            self.native.lock().unwrap().take();
        }
    }
}

/// Windows WASAPI device-change & WM_POWERBROADCAST resume event adapter.
pub struct WindowsDeviceMonitor {
    last_mic: Mutex<Option<String>>,
    events: Mutex<Vec<DeviceEvent>>,
}

impl Default for WindowsDeviceMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsDeviceMonitor {
    pub fn new() -> Self {
        Self {
            last_mic: Mutex::new(None),
            events: Mutex::new(Vec::new()),
        }
    }

    pub fn push_event(&self, ev: DeviceEvent) {
        self.events.lock().unwrap().push(ev);
    }
}

impl DeviceMonitor for WindowsDeviceMonitor {
    fn current_default_mic(&self) -> Result<Option<String>, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            return Ok(CpalCaptureSource::default_input_device_name());
        }
        #[cfg(not(target_os = "windows"))]
        {
            Ok(None)
        }
    }

    fn poll_events(&self) -> Result<Vec<DeviceEvent>, PlatformError> {
        let mut events: Vec<DeviceEvent> = std::mem::take(&mut *self.events.lock().unwrap());
        #[cfg(target_os = "windows")]
        {
            events.extend(win32::drain_power_events());
        }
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

/// Windows microphone privacy permission adapter.
/// Inspects HKCU/HKLM `CapabilityAccessManager\ConsentStore\microphone` (and `NonPackaged`).
pub struct WindowsPermissions;

impl Default for WindowsPermissions {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsPermissions {
    pub fn new() -> Self {
        Self
    }
}

impl PermissionsAdapter for WindowsPermissions {
    fn microphone_status(&self) -> Result<MicPermission, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            return Ok(win32::microphone_consent_status());
        }
        #[cfg(not(target_os = "windows"))]
        {
            Ok(MicPermission::Unknown)
        }
    }

    fn request_microphone(&self) -> Result<MicPermission, PlatformError> {
        self.microphone_status()
    }
}

/// Real WASAPI microphone capture source backed by `cpal` (`CpalCaptureSource`).
/// Calling `stop()` synchronously drops the underlying `cpal::Stream` to release the microphone.
pub struct WasapiCaptureHook {
    inner: CpalCaptureSource,
}

impl WasapiCaptureHook {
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

impl AudioCaptureSource for WasapiCaptureHook {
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

#[cfg(target_os = "windows")]
pub fn open_browser(url: &str) -> Result<(), String> {
    win32::shell_open(url)
}

#[cfg(target_os = "windows")]
mod win32 {
    use super::{
        encode_notify_tip, parse_consent_store_value, CONSENT_STORE_MIC_KEY,
        CONSENT_STORE_MIC_NONPACKAGED_KEY, RUN_REGISTRY_KEY,
    };
    use memobaton_desktop_core::platform::{
        DeviceEvent, MicPermission, PlatformError, TrayAction, TrayMenuState,
    };
    use std::collections::VecDeque;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::{Arc, Mutex, OnceLock};
    use std::thread::{self, JoinHandle};

    const CRED_TYPE_GENERIC: u32 = 1;
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    const ERROR_NOT_FOUND: u32 = 1168;
    const HKEY_CURRENT_USER: isize = -2147483647;
    const HKEY_LOCAL_MACHINE: isize = -2147483646;
    const KEY_READ: u32 = 0x20019;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_SZ: u32 = 1;

    const NIM_ADD: u32 = 0x0000_0000;
    const NIM_MODIFY: u32 = 0x0000_0001;
    const NIM_DELETE: u32 = 0x0000_0002;
    const NIF_MESSAGE: u32 = 0x0000_0001;
    const NIF_ICON: u32 = 0x0000_0002;
    const NIF_TIP: u32 = 0x0000_0004;

    const WM_DESTROY: u32 = 0x0002;
    const WM_CLOSE: u32 = 0x0010;
    const WM_COMMAND: u32 = 0x0111;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_POWERBROADCAST: u32 = 0x0218;
    const PBT_APMSUSPEND: usize = 0x0004;
    const PBT_APMRESUMESUSPEND: usize = 0x0007;
    const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
    const WM_APP_TRAY: u32 = 0x8001; // WM_APP + 1
    const WM_APP_UPDATE: u32 = 0x8002; // WM_APP + 2

    const IMAGE_ICON: u32 = 1;
    const LR_LOADFROMFILE: u32 = 0x0010;
    const LR_DEFAULTSIZE: u32 = 0x0040;

    const MF_STRING: u32 = 0x0000;
    const MF_GRAYED: u32 = 0x0001;
    const MF_SEPARATOR: u32 = 0x0800;
    const TPM_RIGHTBUTTON: u32 = 0x0002;
    const TPM_BOTTOMALIGN: u32 = 0x0020;
    const IDI_APPLICATION: usize = 32512;

    const CMD_TOGGLE_REC: usize = 1001;
    const CMD_MODE_LOCAL: usize = 1002;
    const CMD_MODE_REMOTE: usize = 1003;
    const CMD_OPEN_WEB: usize = 1004;
    const CMD_FLUSH_QUEUE: usize = 1005;
    const CMD_QUIT: usize = 1006;

    #[repr(C)]
    struct CredentialW {
        flags: u32,
        cred_type: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: u64,
        credential_blob_size: u32,
        credential_blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut core::ffi::c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[repr(C)]
    #[derive(Copy, Clone, PartialEq, Eq)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct NotifyIconDataW {
        cb_size: u32,
        hwnd: isize,
        uid: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: isize,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_timeout_or_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: Guid,
        h_balloon_icon: isize,
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: isize,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: Point,
    }

    #[repr(C)]
    struct WndClassExW {
        cb_size: u32,
        style: u32,
        lpfn_wnd_proc: Option<unsafe extern "system" fn(isize, u32, usize, isize) -> isize>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: isize,
        h_icon: isize,
        h_cursor: isize,
        hbr_background: isize,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
        h_icon_sm: isize,
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn CredWriteW(cred: *const CredentialW, flags: u32) -> i32;
        fn CredReadW(
            target: *const u16,
            cred_type: u32,
            flags: u32,
            out: *mut *mut CredentialW,
        ) -> i32;
        fn CredDeleteW(target: *const u16, cred_type: u32, flags: u32) -> i32;
        fn CredFree(buf: *mut core::ffi::c_void);
        fn RegOpenKeyExW(
            key: isize,
            sub_key: *const u16,
            options: u32,
            desired: u32,
            out: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            key: isize,
            value_name: *const u16,
            reserved: *mut u32,
            reg_type: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegSetValueExW(
            key: isize,
            value_name: *const u16,
            reserved: u32,
            reg_type: u32,
            data: *const u8,
            data_len: u32,
        ) -> i32;
        fn RegDeleteValueW(key: isize, value_name: *const u16) -> i32;
        fn RegCloseKey(key: isize) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLastError() -> u32;
        fn GetModuleHandleW(module_name: *const u16) -> isize;
        fn GetUserDefaultUILanguage() -> u16;
        fn LoadLibraryW(lib_file_name: *const u16) -> isize;
        fn GetProcAddress(module: isize, proc_name: *const u8) -> *const core::ffi::c_void;
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(pv_reserved: *mut core::ffi::c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
    }

    pub fn preferred_language_tag() -> Option<String> {
        let lang_id = unsafe { GetUserDefaultUILanguage() };
        if (lang_id & 0x03ff) == 0x04 {
            Some("zh".into())
        } else {
            Some("en".into())
        }
    }

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: isize,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
        fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NotifyIconDataW) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassExW(wc: *const WndClassExW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: isize,
            menu: isize,
            instance: isize,
            param: *mut core::ffi::c_void,
        ) -> isize;
        fn DefWindowProcW(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn DestroyWindow(hwnd: isize) -> i32;
        fn PostMessageW(hwnd: isize, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn PostQuitMessage(exit_code: i32);
        fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn LoadIconW(instance: isize, icon_name: *const u16) -> isize;
        fn LoadImageW(
            instance: isize,
            name: *const u16,
            img_type: u32,
            cx: i32,
            cy: i32,
            fu_load: u32,
        ) -> isize;
        fn CreatePopupMenu() -> isize;
        fn DestroyMenu(menu: isize) -> i32;
        fn AppendMenuW(menu: isize, flags: u32, id: usize, item: *const u16) -> i32;
        fn TrackPopupMenu(
            menu: isize,
            flags: u32,
            x: i32,
            y: i32,
            reserved: i32,
            hwnd: isize,
            rect: *const core::ffi::c_void,
        ) -> i32;
        fn GetCursorPos(pt: *mut Point) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn ShowWindow(hwnd: isize, n_cmd_show: i32) -> i32;
        fn UpdateWindow(hwnd: isize) -> i32;
        fn GetClientRect(hwnd: isize, lp_rect: *mut Rect) -> i32;
        fn LoadCursorW(instance: isize, cursor_name: *const u16) -> isize;
    }

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const WM_APP_SHOW_PANEL: u32 = 0x8003;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_SIZE: u32 = 0x0005;
    const SW_HIDE: i32 = 0;
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;
    const WS_OVERLAPPED: u32 = 0x0000_0000;
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_SYSMENU: u32 = 0x0008_0000;
    const WS_MINIMIZEBOX: u32 = 0x0002_0000;
    const CW_USEDEFAULT: i32 = -2147483648;
    const IDC_ARROW: usize = 32512;
    const E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;

    const IID_IUNKNOWN: Guid = Guid {
        data1: 0x0000_0000,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };
    const IID_ENV_HANDLER: Guid = Guid {
        data1: 0x4e8a_3389,
        data2: 0xc9d8,
        data3: 0x4bd2,
        data4: [0xb6, 0xb5, 0x12, 0x4f, 0xee, 0x6c, 0xc1, 0x4d],
    };
    const IID_CTRL_HANDLER: Guid = Guid {
        data1: 0x6c48_19f3,
        data2: 0xc9b7,
        data3: 0x4260,
        data4: [0x81, 0x27, 0xc9, 0xf5, 0xbd, 0xe7, 0xf6, 0x8c],
    };

    #[repr(C)]
    #[derive(Copy, Clone, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(Some(0)).collect()
    }

    fn read_reg_sz(root: isize, sub_key: &str, value_name: &str) -> Option<String> {
        let sub = to_wide(sub_key);
        let val = to_wide(value_name);
        let mut hkey: isize = 0;
        let rc = unsafe { RegOpenKeyExW(root, sub.as_ptr(), 0, KEY_READ, &mut hkey) };
        if rc != 0 {
            return None;
        }
        let mut reg_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                val.as_ptr(),
                ptr::null_mut(),
                &mut reg_type,
                ptr::null_mut(),
                &mut byte_len,
            )
        };
        if q1 != 0 || reg_type != REG_SZ || byte_len < 2 {
            unsafe { RegCloseKey(hkey) };
            return None;
        }
        let mut buf = vec![0u8; byte_len as usize];
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                val.as_ptr(),
                ptr::null_mut(),
                &mut reg_type,
                buf.as_mut_ptr(),
                &mut byte_len,
            )
        };
        unsafe { RegCloseKey(hkey) };
        if q2 != 0 {
            return None;
        }
        let usable_len = (byte_len as usize).min(buf.len());
        let units: Vec<u16> = buf[..usable_len]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&u| u != 0)
            .collect();
        Some(String::from_utf16_lossy(&units))
    }

    /// Inspect HKCU/HKLM `CapabilityAccessManager\ConsentStore\microphone` (and `NonPackaged`).
    /// Only an explicit `"Deny"` blocks Win32 desktop recording; absent/other values allow (`Granted`).
    pub fn microphone_consent_status() -> MicPermission {
        // System-wide machine policy deny overrides per-user allow.
        if let Some(val) = read_reg_sz(HKEY_LOCAL_MACHINE, CONSENT_STORE_MIC_KEY, "Value") {
            if parse_consent_store_value(&val) == MicPermission::Denied {
                return MicPermission::Denied;
            }
        }
        // Per-user desktop app (NonPackaged) deny overrides global allow.
        if let Some(val) =
            read_reg_sz(HKEY_CURRENT_USER, CONSENT_STORE_MIC_NONPACKAGED_KEY, "Value")
        {
            if parse_consent_store_value(&val) == MicPermission::Denied {
                return MicPermission::Denied;
            }
        }
        if let Some(val) = read_reg_sz(HKEY_CURRENT_USER, CONSENT_STORE_MIC_KEY, "Value") {
            if parse_consent_store_value(&val) == MicPermission::Denied {
                return MicPermission::Denied;
            }
        }
        MicPermission::Granted
    }

    struct SharedTrayState {
        menu_state: Mutex<TrayMenuState>,
        actions: Mutex<VecDeque<TrayAction>>,
        power_events: Mutex<VecDeque<DeviceEvent>>,
        cached_icon: Mutex<Option<isize>>,
        tray_hwnd: Mutex<isize>,
        panel_url: Mutex<String>,
        panel_loaded_url: Mutex<String>,
        panel_hwnd: Mutex<isize>,
        wv_controller: Mutex<usize>,
        wv_view: Mutex<usize>,
    }

    fn tray_shared() -> &'static Arc<SharedTrayState> {
        static SHARED: OnceLock<Arc<SharedTrayState>> = OnceLock::new();
        SHARED.get_or_init(|| {
            Arc::new(SharedTrayState {
                menu_state: Mutex::new(TrayMenuState {
                    local_server_running: false,
                    recording_active: false,
                    recording_paused: false,
                    voice_active: false,
                    autostart: false,
                    pending_uploads: 0,
                    total_uploads: 0,
                    paused_reason: None,
                    target_summary: "unpaired".into(),
                    tooltip: "MemoBaton".into(),
                }),
                actions: Mutex::new(VecDeque::new()),
                power_events: Mutex::new(VecDeque::new()),
                cached_icon: Mutex::new(None),
                tray_hwnd: Mutex::new(0),
                panel_url: Mutex::new(String::new()),
                panel_loaded_url: Mutex::new(String::new()),
                panel_hwnd: Mutex::new(0),
                wv_controller: Mutex::new(0),
                wv_view: Mutex::new(0),
            })
        })
    }

    pub fn drain_power_events() -> Vec<DeviceEvent> {
        tray_shared().power_events.lock().unwrap().drain(..).collect()
    }

    fn locate_tray_icon() -> Option<PathBuf> {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                for cand in [dir.join("memobaton.ico"), dir.join("assets").join("memobaton.ico")] {
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
        }
        for rel in [
            "assets/memobaton.ico",
            "rust/desktop/assets/memobaton.ico",
            "../../assets/memobaton.ico",
        ] {
            let p = PathBuf::from(rel);
            if p.is_file() {
                return Some(p);
            }
        }
        None
    }

    unsafe fn tray_icon_handle() -> isize {
        let mut guard = tray_shared().cached_icon.lock().unwrap();
        if let Some(h) = *guard {
            if h != 0 {
                return h;
            }
        }
        let mut h_icon = 0;
        if let Some(icon_path) = locate_tray_icon() {
            let wide = to_wide(&icon_path.display().to_string());
            h_icon = LoadImageW(
                0,
                wide.as_ptr(),
                IMAGE_ICON,
                0,
                0,
                LR_LOADFROMFILE | LR_DEFAULTSIZE,
            );
        }
        if h_icon == 0 {
            h_icon = LoadIconW(0, IDI_APPLICATION as *const u16);
        }
        *guard = Some(h_icon);
        h_icon
    }

    unsafe fn make_nid(hwnd: isize, tooltip: &str) -> NotifyIconDataW {
        let mut nid: NotifyIconDataW = std::mem::zeroed();
        nid.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
        nid.hwnd = hwnd;
        nid.uid = 1;
        nid.u_flags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.u_callback_message = WM_APP_TRAY;
        nid.h_icon = tray_icon_handle();
        nid.sz_tip = encode_notify_tip(tooltip);
        nid
    }

    unsafe fn show_context_menu(hwnd: isize) {
        let st = tray_shared().menu_state.lock().unwrap().clone();
        let model = super::super::build_tray_menu_model(&st);
        let hmenu = CreatePopupMenu();
        if hmenu == 0 {
            return;
        }
        let summary = to_wide(&model.summary_line);
        AppendMenuW(hmenu, MF_STRING | MF_GRAYED, 0, summary.as_ptr());
        AppendMenuW(hmenu, MF_SEPARATOR, 0, ptr::null());

        let rec_label = to_wide(&model.toggle_recording_label);
        AppendMenuW(hmenu, MF_STRING, CMD_TOGGLE_REC, rec_label.as_ptr());

        for &(id,label) in &model.shortcuts {
            AppendMenuW(hmenu, MF_STRING, id, to_wide(label).as_ptr());
        }
        AppendMenuW(hmenu, MF_SEPARATOR, 0, ptr::null());
        let local_label = to_wide(&model.mode_local_label);
        AppendMenuW(hmenu, MF_STRING, CMD_MODE_LOCAL, local_label.as_ptr());

        let remote_label = to_wide(&model.mode_remote_label);
        AppendMenuW(hmenu, MF_STRING, CMD_MODE_REMOTE, remote_label.as_ptr());

        AppendMenuW(hmenu, MF_SEPARATOR, 0, ptr::null());
        let open_label = to_wide(&model.open_web_label);
        AppendMenuW(hmenu, MF_STRING, CMD_OPEN_WEB, open_label.as_ptr());
        let flush_label = to_wide(&model.flush_queue_label);
        AppendMenuW(
            hmenu,
            if model.can_flush {
                MF_STRING
            } else {
                MF_GRAYED
            },
            CMD_FLUSH_QUEUE,
            flush_label.as_ptr(),
        );
        AppendMenuW(hmenu, MF_SEPARATOR, 0, ptr::null());
        let quit_label = to_wide(&model.quit_label);
        AppendMenuW(hmenu, MF_STRING, CMD_QUIT, quit_label.as_ptr());

        let mut pt = Point { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(
            hmenu,
            TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            ptr::null(),
        );
        DestroyMenu(hmenu);
    }

    pub fn show_panel_window(url: &str) -> Result<(), String> {
        let tray_hwnd = *tray_shared().tray_hwnd.lock().unwrap();
        if tray_hwnd == 0 {
            return Err("tray thread not running".into());
        }
        *tray_shared().panel_url.lock().unwrap() = url.to_string();
        unsafe {
            PostMessageW(tray_hwnd, WM_APP_SHOW_PANEL, 0, 0);
        }
        Ok(())
    }

    // Minimal COM vtables verified directly against Microsoft WebView2 SDK 1.0.4443.33 WebView2.h.
    #[repr(C)]
    struct ComHandlerVtbl {
        query_interface: unsafe extern "system" fn(
            *mut ComHandler,
            *const core::ffi::c_void,
            *mut *mut core::ffi::c_void,
        ) -> i32,
        add_ref: unsafe extern "system" fn(*mut ComHandler) -> u32,
        release: unsafe extern "system" fn(*mut ComHandler) -> u32,
        invoke: unsafe extern "system" fn(*mut ComHandler, i32, *mut core::ffi::c_void) -> i32,
    }

    #[repr(C)]
    struct ComHandler {
        vtbl: *const ComHandlerVtbl,
        ref_count: std::sync::atomic::AtomicU32,
        iid: Guid,
        on_invoke: fn(i32, *mut core::ffi::c_void),
    }

    unsafe extern "system" fn handler_qi(
        this: *mut ComHandler,
        riid: *const core::ffi::c_void,
        ppv: *mut *mut core::ffi::c_void,
    ) -> i32 {
        if ppv.is_null() {
            return E_NOINTERFACE;
        }
        if !riid.is_null() {
            let wanted = *(riid as *const Guid);
            if wanted == IID_IUNKNOWN || wanted == (*this).iid {
                *ppv = this as *mut core::ffi::c_void;
                handler_add_ref(this);
                return 0; // S_OK
            }
        }
        *ppv = ptr::null_mut();
        E_NOINTERFACE
    }

    unsafe extern "system" fn handler_add_ref(this: *mut ComHandler) -> u32 {
        (*this)
            .ref_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1
    }

    unsafe extern "system" fn handler_release(this: *mut ComHandler) -> u32 {
        let prev = (*this)
            .ref_count
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        if prev == 1 {
            drop(Box::from_raw(this));
        }
        prev - 1
    }

    unsafe extern "system" fn handler_invoke(
        this: *mut ComHandler,
        hr: i32,
        obj: *mut core::ffi::c_void,
    ) -> i32 {
        ((*this).on_invoke)(hr, obj);
        0
    }

    static COM_HANDLER_VTBL: ComHandlerVtbl = ComHandlerVtbl {
        query_interface: handler_qi,
        add_ref: handler_add_ref,
        release: handler_release,
        invoke: handler_invoke,
    };

    fn make_com_handler(iid: Guid, on_invoke: fn(i32, *mut core::ffi::c_void)) -> *mut ComHandler {
        Box::into_raw(Box::new(ComHandler {
            vtbl: &COM_HANDLER_VTBL,
            ref_count: std::sync::atomic::AtomicU32::new(1),
            iid,
            on_invoke,
        }))
    }

    unsafe fn vtbl_entry(obj: *mut core::ffi::c_void, index: usize) -> *const core::ffi::c_void {
        let vtbl = *(obj as *const *const *const core::ffi::c_void);
        *vtbl.add(index)
    }

    unsafe fn com_release(obj: *mut core::ffi::c_void) {
        if !obj.is_null() {
            let f: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32 =
                std::mem::transmute(vtbl_entry(obj, 2));
            f(obj);
        }
    }

    unsafe fn resize_webview(hwnd: isize) {
        let ctrl = *tray_shared().wv_controller.lock().unwrap() as *mut core::ffi::c_void;
        if ctrl.is_null() || hwnd == 0 {
            return;
        }
        let mut rect = Rect::default();
        GetClientRect(hwnd, &mut rect);
        // ICoreWebView2Controller::put_Bounds = slot 6
        let put_bounds: unsafe extern "system" fn(*mut core::ffi::c_void, Rect) -> i32 =
            std::mem::transmute(vtbl_entry(ctrl, 6));
        put_bounds(ctrl, rect);
    }

    unsafe fn set_webview_visible(visible: bool) {
        let ctrl = *tray_shared().wv_controller.lock().unwrap() as *mut core::ffi::c_void;
        if ctrl.is_null() {
            return;
        }
        // ICoreWebView2Controller::put_IsVisible = slot 4
        let put_vis: unsafe extern "system" fn(*mut core::ffi::c_void, i32) -> i32 =
            std::mem::transmute(vtbl_entry(ctrl, 4));
        put_vis(ctrl, if visible { 1 } else { 0 });
    }

    unsafe fn navigate_webview(url: &str) {
        let view = *tray_shared().wv_view.lock().unwrap() as *mut core::ffi::c_void;
        if view.is_null() || url.is_empty() {
            return;
        }
        let wide = to_wide(url);
        // ICoreWebView2::Navigate = slot 5
        let nav: unsafe extern "system" fn(*mut core::ffi::c_void, *const u16) -> i32 =
            std::mem::transmute(vtbl_entry(view, 5));
        nav(view, wide.as_ptr());
        *tray_shared().panel_loaded_url.lock().unwrap() = url.to_string();
    }

    unsafe fn hide_panel_and_open_browser() {
        let hwnd = *tray_shared().panel_hwnd.lock().unwrap();
        if hwnd != 0 {
            ShowWindow(hwnd, SW_HIDE);
        }
        let url = tray_shared().panel_url.lock().unwrap().clone();
        if !url.is_empty() {
            let _ = super::open_browser(&url);
        }
    }

    fn on_ctrl_created(hr: i32, ctrl: *mut core::ffi::c_void) {
        if hr < 0 || ctrl.is_null() {
            tracing::warn!(hr, "WebView2 controller creation failed; opening in browser");
            unsafe { hide_panel_and_open_browser() };
            return;
        }
        unsafe {
            // AddRef controller to retain ownership in SharedTrayState.
            let add_ref: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32 =
                std::mem::transmute(vtbl_entry(ctrl, 1));
            add_ref(ctrl);
            *tray_shared().wv_controller.lock().unwrap() = ctrl as usize;

            let mut view: *mut core::ffi::c_void = ptr::null_mut();
            // ICoreWebView2Controller::get_CoreWebView2 = slot 25
            let get_wv: unsafe extern "system" fn(
                *mut core::ffi::c_void,
                *mut *mut core::ffi::c_void,
            ) -> i32 = std::mem::transmute(vtbl_entry(ctrl, 25));
            if get_wv(ctrl, &mut view) >= 0 && !view.is_null() {
                *tray_shared().wv_view.lock().unwrap() = view as usize;
            }

            let hwnd = *tray_shared().panel_hwnd.lock().unwrap();
            resize_webview(hwnd);
            set_webview_visible(true);

            let url = tray_shared().panel_url.lock().unwrap().clone();
            navigate_webview(&url);
        }
    }

    fn on_env_created(hr: i32, env: *mut core::ffi::c_void) {
        if hr < 0 || env.is_null() {
            tracing::warn!(hr, "WebView2 environment creation failed; opening in browser");
            unsafe { hide_panel_and_open_browser() };
            return;
        }
        unsafe {
            let hwnd = *tray_shared().panel_hwnd.lock().unwrap();
            let handler = make_com_handler(IID_CTRL_HANDLER, on_ctrl_created);
            // ICoreWebView2Environment::CreateCoreWebView2Controller = slot 3
            let create_ctrl: unsafe extern "system" fn(
                *mut core::ffi::c_void,
                isize,
                *mut ComHandler,
            ) -> i32 = std::mem::transmute(vtbl_entry(env, 3));
            let rc = create_ctrl(env, hwnd, handler);
            handler_release(handler);
            if rc < 0 {
                tracing::warn!(hr = rc, "CreateCoreWebView2Controller failed; opening in browser");
                hide_panel_and_open_browser();
            }
        }
    }

    unsafe fn init_webview2(hwnd: isize) -> Result<(), String> {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
        let loader_path = exe_dir
            .as_ref()
            .map(|d| d.join("WebView2Loader.dll"))
            .filter(|p| p.is_file())
            .ok_or_else(|| "WebView2Loader.dll missing next to executable".to_string())?;
        let loader_wide = to_wide(&loader_path.display().to_string());
        let module = LoadLibraryW(loader_wide.as_ptr());
        if module == 0 {
            return Err("LoadLibraryW(WebView2Loader.dll) failed".into());
        }
        let proc = GetProcAddress(module, b"CreateCoreWebView2EnvironmentWithOptions\0".as_ptr());
        if proc.is_null() {
            return Err("CreateCoreWebView2EnvironmentWithOptions export missing".into());
        }
        type CreateEnvFn = unsafe extern "system" fn(
            *const u16,
            *const u16,
            *mut core::ffi::c_void,
            *mut ComHandler,
        ) -> i32;
        let create_env: CreateEnvFn = std::mem::transmute(proc);

        let data_dir = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("MemoBaton")
            .join("webview2-data");
        let _ = std::fs::create_dir_all(&data_dir);
        let data_wide = to_wide(&data_dir.display().to_string());

        let handler = make_com_handler(IID_ENV_HANDLER, on_env_created);
        let hr = create_env(ptr::null(), data_wide.as_ptr(), ptr::null_mut(), handler);
        handler_release(handler);
        if hr < 0 {
            return Err(format!("CreateCoreWebView2EnvironmentWithOptions hr=0x{hr:08x}"));
        }
        let _ = hwnd;
        Ok(())
    }

    unsafe extern "system" fn panel_wnd_proc(
        hwnd: isize,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        match msg {
            WM_SIZE => {
                resize_webview(hwnd);
                0
            }
            WM_CLOSE => {
                set_webview_visible(false);
                ShowWindow(hwnd, SW_HIDE);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w_param, l_param),
        }
    }

    unsafe fn ensure_and_show_panel() {
        let url = tray_shared().panel_url.lock().unwrap().clone();
        let existing = *tray_shared().panel_hwnd.lock().unwrap();
        if existing != 0 {
            ShowWindow(existing, SW_RESTORE);
            ShowWindow(existing, SW_SHOW);
            SetForegroundWindow(existing);
            resize_webview(existing);
            set_webview_visible(true);
            let loaded = tray_shared().panel_loaded_url.lock().unwrap().clone();
            if loaded != url {
                navigate_webview(&url);
            }
            return;
        }
        let hinstance = GetModuleHandleW(ptr::null());
        let class_name = to_wide("MemoBatonPanelWindow");
        let wc = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: Some(panel_wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinstance,
            h_icon: tray_icon_handle(),
            h_cursor: LoadCursorW(0, IDC_ARROW as *const u16),
            hbr_background: 6, // COLOR_WINDOW + 1
            lpsz_menu_name: ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: tray_icon_handle(),
        };
        RegisterClassExW(&wc);
        let title = to_wide("续记 MemoBaton");
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            406,
            640,
            0,
            0,
            hinstance,
            ptr::null_mut(),
        );
        if hwnd == 0 {
            tracing::warn!("panel CreateWindowExW failed; opening in browser");
            if !url.is_empty() {
                let _ = super::open_browser(&url);
            }
            return;
        }
        *tray_shared().panel_hwnd.lock().unwrap() = hwnd;
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetForegroundWindow(hwnd);
        if let Err(err) = init_webview2(hwnd) {
            tracing::warn!(%err, "WebView2 unavailable; opening panel in browser");
            ShowWindow(hwnd, SW_HIDE);
            if !url.is_empty() {
                let _ = super::open_browser(&url);
            }
        }
    }

    unsafe fn cleanup_panel() {
        let view = *tray_shared().wv_view.lock().unwrap() as *mut core::ffi::c_void;
        *tray_shared().wv_view.lock().unwrap() = 0;
        com_release(view);
        let ctrl = *tray_shared().wv_controller.lock().unwrap() as *mut core::ffi::c_void;
        *tray_shared().wv_controller.lock().unwrap() = 0;
        if !ctrl.is_null() {
            // ICoreWebView2Controller::Close = slot 24
            let close: unsafe extern "system" fn(*mut core::ffi::c_void) -> i32 =
                std::mem::transmute(vtbl_entry(ctrl, 24));
            close(ctrl);
            com_release(ctrl);
        }
        let hwnd = *tray_shared().panel_hwnd.lock().unwrap();
        *tray_shared().panel_hwnd.lock().unwrap() = 0;
        if hwnd != 0 {
            DestroyWindow(hwnd);
        }
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: isize,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        match msg {
            WM_APP_TRAY => {
                let ev = (l_param as u32) & 0xFFFF;
                if ev == WM_RBUTTONUP {
                    show_context_menu(hwnd);
                } else if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                    tray_shared()
                        .actions
                        .lock()
                        .unwrap()
                        .push_back(TrayAction::ShowPanel);
                }
                0
            }
            WM_APP_SHOW_PANEL => {
                ensure_and_show_panel();
                0
            }
            WM_APP_UPDATE => {
                let st = tray_shared().menu_state.lock().unwrap().clone();
                let model = super::super::build_tray_menu_model(&st);
                let nid = make_nid(hwnd, &model.tooltip);
                Shell_NotifyIconW(NIM_MODIFY, &nid);
                0
            }
            WM_POWERBROADCAST => {
                match w_param {
                    PBT_APMSUSPEND => {
                        tray_shared()
                            .power_events
                            .lock()
                            .unwrap()
                            .push_back(DeviceEvent::SystemSleeping);
                    }
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                        tray_shared()
                            .power_events
                            .lock()
                            .unwrap()
                            .push_back(DeviceEvent::SystemResumed);
                    }
                    _ => {}
                }
                1
            }
            WM_COMMAND => {
                let cmd = w_param & 0xFFFF;
                let action = match cmd {
                    CMD_TOGGLE_REC => Some(TrayAction::ToggleRecording),
                    CMD_MODE_LOCAL => Some(TrayAction::SwitchToLocal),
                    CMD_MODE_REMOTE => Some(TrayAction::SwitchToRemote),
                    CMD_OPEN_WEB => Some(TrayAction::OpenWeb),
                    CMD_FLUSH_QUEUE => Some(TrayAction::FlushQueue),
                    CMD_QUIT => Some(TrayAction::Quit),
                    _ => super::super::shortcut(cmd),
                };
                if let Some(a) = action {
                    tray_shared().actions.lock().unwrap().push_back(a);
                }
                0
            }
            WM_CLOSE => {
                cleanup_panel();
                let mut nid: NotifyIconDataW = std::mem::zeroed();
                nid.cb_size = std::mem::size_of::<NotifyIconDataW>() as u32;
                nid.hwnd = hwnd;
                nid.uid = 1;
                Shell_NotifyIconW(NIM_DELETE, &nid);
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w_param, l_param),
        }
    }

    pub struct TrayWindowHandle {
        hwnd: isize,
        thread: Option<JoinHandle<()>>,
    }

    impl TrayWindowHandle {
        pub fn spawn() -> Result<Self, String> {
            let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<isize, String>>(1);
            let thread = thread::Builder::new()
                .name("memobaton-win-tray".into())
                .spawn(move || unsafe {
                    let _ = CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED);
                    let hinstance = GetModuleHandleW(ptr::null());
                    let class_name = to_wide("MemoBatonTrayWindow");
                    let wc = WndClassExW {
                        cb_size: std::mem::size_of::<WndClassExW>() as u32,
                        style: 0,
                        lpfn_wnd_proc: Some(tray_wnd_proc),
                        cb_cls_extra: 0,
                        cb_wnd_extra: 0,
                        h_instance: hinstance,
                        h_icon: 0,
                        h_cursor: 0,
                        hbr_background: 0,
                        lpsz_menu_name: ptr::null(),
                        lpsz_class_name: class_name.as_ptr(),
                        h_icon_sm: 0,
                    };
                    RegisterClassExW(&wc);
                    let title = to_wide("MemoBatonTray");
                    // Hidden top-level window (parent = 0, not shown) so WM_POWERBROADCAST is delivered.
                    let hwnd = CreateWindowExW(
                        0,
                        class_name.as_ptr(),
                        title.as_ptr(),
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        hinstance,
                        ptr::null_mut(),
                    );
                    if hwnd == 0 {
                        let _ = ready_tx.send(Err(format!(
                            "CreateWindowExW failed (win32 error {})",
                            GetLastError()
                        )));
                        return;
                    }
                    let tip = tray_shared().menu_state.lock().unwrap().tooltip.clone();
                    let nid = make_nid(hwnd, &tip);
                    if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
                        DestroyWindow(hwnd);
                        let _ = ready_tx.send(Err("Shell_NotifyIconW(NIM_ADD) failed".into()));
                        return;
                    }
                    *tray_shared().tray_hwnd.lock().unwrap() = hwnd;
                    let _ = ready_tx.send(Ok(hwnd));

                    let mut msg: Msg = std::mem::zeroed();
                    while GetMessageW(&mut msg, 0, 0, 0) > 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    *tray_shared().tray_hwnd.lock().unwrap() = 0;
                    cleanup_panel();
                    CoUninitialize();
                })
                .map_err(|e| format!("failed spawning tray thread: {e}"))?;

            let hwnd = ready_rx
                .recv()
                .map_err(|_| "tray thread exited before initializing".to_string())??;
            Ok(Self {
                hwnd,
                thread: Some(thread),
            })
        }

        pub fn update(&self, state: &TrayMenuState) {
            *tray_shared().menu_state.lock().unwrap() = state.clone();
            unsafe {
                PostMessageW(self.hwnd, WM_APP_UPDATE, 0, 0);
            }
        }

        pub fn drain_actions(&self) -> Vec<TrayAction> {
            tray_shared().actions.lock().unwrap().drain(..).collect()
        }
    }

    impl Drop for TrayWindowHandle {
        fn drop(&mut self) {
            unsafe {
                PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    pub fn cred_write(target: &str, secret: &str) -> Result<(), PlatformError> {
        let mut target_w = to_wide(target);
        let mut user_w = to_wide("memobaton");
        let bytes = secret.as_bytes();
        let cred = CredentialW {
            flags: 0,
            cred_type: CRED_TYPE_GENERIC,
            target_name: target_w.as_mut_ptr(),
            comment: ptr::null_mut(),
            last_written: 0,
            credential_blob_size: bytes.len() as u32,
            credential_blob: bytes.as_ptr() as *mut u8,
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: ptr::null_mut(),
            target_alias: ptr::null_mut(),
            user_name: user_w.as_mut_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(PlatformError::SecretStore(format!(
                "CredWriteW failed (win32 error {err})"
            )));
        }
        Ok(())
    }

    pub fn cred_read(target: &str) -> Result<Option<String>, PlatformError> {
        let target_w = to_wide(target);
        let mut out: *mut CredentialW = ptr::null_mut();
        let ok = unsafe { CredReadW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0, &mut out) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(PlatformError::SecretStore(format!(
                "CredReadW failed (win32 error {err})"
            )));
        }
        let secret = unsafe {
            let cred = &*out;
            let s = if cred.credential_blob.is_null() || cred.credential_blob_size == 0 {
                String::new()
            } else {
                let slice = std::slice::from_raw_parts(
                    cred.credential_blob,
                    cred.credential_blob_size as usize,
                );
                String::from_utf8_lossy(slice).to_string()
            };
            CredFree(out as *mut core::ffi::c_void);
            s
        };
        Ok(Some(secret))
    }

    pub fn cred_delete(target: &str) -> Result<(), PlatformError> {
        let target_w = to_wide(target);
        let ok = unsafe { CredDeleteW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err != ERROR_NOT_FOUND {
                return Err(PlatformError::SecretStore(format!(
                    "CredDeleteW failed (win32 error {err})"
                )));
            }
        }
        Ok(())
    }

    pub fn run_key_exists(value_name: &str) -> Result<bool, PlatformError> {
        let sub = to_wide(RUN_REGISTRY_KEY);
        let val = to_wide(value_name);
        let mut hkey: isize = 0;
        let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_READ, &mut hkey) };
        if rc != 0 {
            return Ok(false);
        }
        let mut len: u32 = 0;
        let qrc = unsafe {
            RegQueryValueExW(
                hkey,
                val.as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut len,
            )
        };
        unsafe { RegCloseKey(hkey) };
        Ok(qrc == 0 && len > 0)
    }

    pub fn run_key_set(value_name: &str, command: &str) -> Result<(), PlatformError> {
        let sub = to_wide(RUN_REGISTRY_KEY);
        let val = to_wide(value_name);
        let data = to_wide(command);
        let mut hkey: isize = 0;
        let rc =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) };
        if rc != 0 {
            return Err(PlatformError::Autostart(format!(
                "RegOpenKeyExW failed: {rc}"
            )));
        }
        let byte_len = (data.len() * std::mem::size_of::<u16>()) as u32;
        let src = unsafe {
            RegSetValueExW(
                hkey,
                val.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                byte_len,
            )
        };
        unsafe { RegCloseKey(hkey) };
        if src != 0 {
            return Err(PlatformError::Autostart(format!(
                "RegSetValueExW failed: {src}"
            )));
        }
        Ok(())
    }

    pub fn run_key_delete(value_name: &str) -> Result<(), PlatformError> {
        let sub = to_wide(RUN_REGISTRY_KEY);
        let val = to_wide(value_name);
        let mut hkey: isize = 0;
        let rc =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, sub.as_ptr(), 0, KEY_SET_VALUE, &mut hkey) };
        if rc != 0 {
            return Ok(());
        }
        let _ = unsafe { RegDeleteValueW(hkey, val.as_ptr()) };
        unsafe { RegCloseKey(hkey) };
        Ok(())
    }

    pub fn shell_open(url: &str) -> Result<(), String> {
        let op = to_wide("open");
        let target = to_wide(url);
        let rc =
            unsafe { ShellExecuteW(0, op.as_ptr(), target.as_ptr(), ptr::null(), ptr::null(), 1) };
        if rc <= 32 {
            return Err(format!("ShellExecuteW failed with code {rc}"));
        }
        Ok(())
    }
}

/// Keep the release tray app windowless, retaining output for terminal launches.
#[cfg(windows)]
pub fn attach_parent_console() {
    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(pid: u32) -> i32;
    }
    if std::env::args_os().len() > 1 {
        unsafe { AttachConsole(u32::MAX); }
    }
}
