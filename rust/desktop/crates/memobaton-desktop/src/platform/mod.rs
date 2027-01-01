//! Native platform adapters for macOS and Windows.

#[allow(dead_code)]
pub mod macos;
#[allow(dead_code)]
pub mod windows;

use memobaton_desktop_core::audio::AudioCaptureSource;
use memobaton_desktop_core::platform::{
    AutostartAdapter, DeviceMonitor, FileSecretStore, PermissionsAdapter, SecretStore, TrayAdapter,
    TrayMenuState,
};
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use memobaton_desktop_core::platform::{
    InMemoryAutostart, InMemoryDeviceMonitor, InMemoryPermissions, InMemoryTray,
};
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiLang {
    Zh,
    En,
}

pub fn parse_ui_lang(tag: &str) -> UiLang {
    if tag.trim().to_ascii_lowercase().starts_with("zh") {
        UiLang::Zh
    } else {
        UiLang::En
    }
}

pub fn detect_ui_lang() -> UiLang {
    if let Ok(val) = std::env::var("MEMOBATON_LANG") {
        if !val.trim().is_empty() {
            return parse_ui_lang(&val);
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(tag) = macos::preferred_language_tag() {
        if !tag.trim().is_empty() {
            return parse_ui_lang(&tag);
        }
    }
    #[cfg(target_os = "windows")]
    if let Some(tag) = windows::preferred_language_tag() {
        if !tag.trim().is_empty() {
            return parse_ui_lang(&tag);
        }
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(key) {
            if !val.trim().is_empty() {
                return parse_ui_lang(&val);
            }
        }
    }
    UiLang::En
}

/// Pure tray/menu-bar view model derived from `TrayMenuState` (unit-testable on any OS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuModel {
    pub status_title: String,
    pub tooltip: String,
    pub summary_line: String,
    pub toggle_recording_label: String,
    pub mode_local_label: String,
    pub mode_remote_label: String,
    pub open_web_label: String,
    pub flush_queue_label: String,
    pub can_flush: bool,
    pub quit_label: String,
    pub shortcuts: Vec<(usize, &'static str)>,
}

pub fn build_tray_menu_model_for_lang(state: &TrayMenuState, lang: UiLang) -> TrayMenuModel {
    let zh = lang == UiLang::Zh;
    let mut shortcuts = vec![(
        19,
        if zh {
            "打开控制面板"
        } else {
            "Open Control Panel"
        },
    )];
    if !state.voice_active && (state.recording_active || state.recording_paused) {
        let label = match (zh, state.recording_paused) {
            (true, true) => "继续录音",
            (true, false) => "暂停录音",
            (false, true) => "Resume",
            (false, false) => "Pause",
        };
        shortcuts.push((10, label));
    }
    shortcuts.extend([
        (
            11,
            if zh {
                "录制声纹…"
            } else {
                "Record voice sample…"
            },
        ),
        (
            12,
            if zh {
                "选择麦克风…"
            } else {
                "Microphone…"
            },
        ),
        (
            13,
            if zh {
                "粘贴授权链接…"
            } else {
                "Pair with link…"
            },
        ),
        (
            14,
            if zh {
                "连接上次的远端"
            } else {
                "Reconnect to remote"
            },
        ),
        (
            15,
            match (zh, state.autostart) {
                (true, true) => "✓ 登录时启动",
                (true, false) => "登录时启动",
                (false, true) => "✓ Start at login",
                (false, false) => "Start at login",
            },
        ),
        (
            16,
            if zh {
                "连接与录音状态…"
            } else {
                "Connection and input level…"
            },
        ),
    ]);
    if state.total_uploads > 0 {
        shortcuts.push((
            17,
            if zh {
                "管理本机待传录音…"
            } else {
                "Manage pending recordings…"
            },
        ));
    }
    let status_title = if state.voice_active {
        "M●".to_string()
    } else if state.paused_reason.is_some() {
        "M!".to_string()
    } else if state.recording_active {
        "M●".to_string()
    } else {
        "M".to_string()
    };
    match lang {
        UiLang::En => {
            let summary_line = format!(
                "Target: {} | Pending: {} current / {} total{}",
                state.target_summary,
                state.pending_uploads,
                state.total_uploads,
                state
                    .paused_reason
                    .as_deref()
                    .map(|r| format!(" (paused: {r})"))
                    .unwrap_or_default()
            );
            TrayMenuModel {
                status_title,
                shortcuts,
                tooltip: state.tooltip.clone(),
                summary_line,
                toggle_recording_label: if state.voice_active {
                    "Stop All Recording".into()
                } else if state.recording_active || state.recording_paused {
                    "Stop Recording".to_string()
                } else {
                    "Start Recording".to_string()
                },
                mode_local_label: if state.local_server_running {
                    "✓ Local Server Running".to_string()
                } else {
                    "Start and Connect Local Server".to_string()
                },
                mode_remote_label: if !state.local_server_running {
                    "Local Server Stopped".to_string()
                } else {
                    "Stop Local Server".to_string()
                },
                open_web_label: "Open Web UI".to_string(),
                can_flush: state.pending_uploads > 0,
                flush_queue_label: format!("Flush Queue ({})", state.pending_uploads),
                quit_label: "Quit MemoBaton".to_string(),
            }
        }
        UiLang::Zh => {
            let target = if state.target_summary == "unpaired" {
                "未配对"
            } else {
                state.target_summary.as_str()
            };
            let paused_suffix = state
                .paused_reason
                .as_deref()
                .map(|r| format!("（已暂停：{r}）"))
                .unwrap_or_default();
            let summary_line = format!(
                "目标：{}｜待传：当前 {} / 全部 {}{}",
                target, state.pending_uploads, state.total_uploads, paused_suffix
            );
            let tooltip = format!(
                "续记｜服务：{}｜录音：{}｜待传：当前 {} / 全部 {}",
                if state.local_server_running {
                    "运行中"
                } else {
                    "已停止"
                },
                if state.voice_active {
                    "录制声纹中"
                } else if state.recording_paused {
                    "已暂停"
                } else if state.recording_active {
                    "录制中"
                } else {
                    "关闭"
                },
                state.pending_uploads,
                state.total_uploads
            );
            TrayMenuModel {
                status_title,
                shortcuts,
                tooltip,
                summary_line,
                toggle_recording_label: if state.voice_active {
                    "停止全部录音".into()
                } else if state.recording_active || state.recording_paused {
                    "停止录音".to_string()
                } else {
                    "开始录音".to_string()
                },
                mode_local_label: if state.local_server_running {
                    "✓ 本机服务运行中".to_string()
                } else {
                    "启动并连接本机服务".to_string()
                },
                mode_remote_label: if !state.local_server_running {
                    "本机服务已停止".to_string()
                } else {
                    "停止本机服务".to_string()
                },
                open_web_label: "打开网页控制台".to_string(),
                can_flush: state.pending_uploads > 0,
                flush_queue_label: format!("立即上传队列 ({})", state.pending_uploads),
                quit_label: "退出续记".to_string(),
            }
        }
    }
}

fn shortcut(id: usize) -> Option<memobaton_desktop_core::TrayAction> {
    use memobaton_desktop_core::TrayAction::*;
    match id {
        10 => Some(PauseResume),
        11 => Some(VoiceSample),
        12 => Some(Microphone),
        13 => Some(PairRemote),
        14 => Some(LastRemote),
        15 => Some(Autostart),
        16 => Some(Connection),
        17 => Some(ManageQueue),
        19 => Some(ShowPanel),
        _ => None,
    }
}

pub fn build_tray_menu_model(state: &TrayMenuState) -> TrayMenuModel {
    build_tray_menu_model_for_lang(state, detect_ui_lang())
}

#[allow(dead_code)]
pub struct PlatformBundle {
    pub secrets: Arc<dyn SecretStore>,
    pub autostart: Arc<dyn AutostartAdapter>,
    pub tray: Arc<dyn TrayAdapter>,
    pub devices: Arc<dyn DeviceMonitor>,
    pub permissions: Arc<dyn PermissionsAdapter>,
    pub platform_name: &'static str,
}

/// Build the default native capture source (`cpal` CoreAudio on macOS, WASAPI on Windows).
pub fn default_capture_source(preferred_device: Option<String>) -> Box<dyn AudioCaptureSource> {
    #[cfg(target_os = "macos")]
    {
        return match preferred_device {
            Some(name) => Box::new(macos::CoreAudioCaptureHook::new(name)),
            None => Box::new(macos::CoreAudioCaptureHook::default_device()),
        };
    }
    #[cfg(target_os = "windows")]
    {
        return match preferred_device {
            Some(name) => Box::new(windows::WasapiCaptureHook::new(name)),
            None => Box::new(windows::WasapiCaptureHook::default_device()),
        };
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Box::new(memobaton_desktop_core::capture::CpalCaptureSource::new(
            preferred_device,
        ))
    }
}

/// Build the default native adapter bundle for the current OS.
/// When `use_file_secrets` is true (e.g. headless CI/tests), uses `0o600` file-backed secrets.
/// When `headless` is true, skips initializing native OS tray/menu bar UI.
pub fn default_platform_bundle(
    state_dir: &Path,
    use_file_secrets: bool,
    headless: bool,
) -> PlatformBundle {
    // A separate --home must never overwrite another installation's login item
    // or its local_console / local_recording credentials.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    let (suffix, args) = {
        let mut args = Vec::new();
        let mut suffix = String::new();
        if state_dir != crate::default_home_dir() {
            let path = std::path::absolute(state_dir).unwrap_or_else(|_| state_dir.to_owned());
            let home = path.to_string_lossy().into_owned();
            let id = memobaton_desktop_core::config::credential_fingerprint(&home);
            suffix = format!(".{}", id.trim_start_matches("sha256:"));
            args.extend(["--home".to_string(), home]);
        }
        if use_file_secrets {
            args.push("--file-secrets".to_string());
        }
        args.push("start".to_string());
        (suffix, args)
    };
    #[cfg(target_os = "macos")]
    {
        let secrets: Arc<dyn SecretStore> = if use_file_secrets {
            Arc::new(FileSecretStore::new(state_dir.join(".secrets")))
        } else {
            Arc::new(macos::MacOsKeychainStore::new(format!("org.memobaton.desktop{suffix}")))
        };
        return PlatformBundle {
            secrets,
            autostart: Arc::new(macos::MacOsLaunchAgent::for_profile(&suffix, args)),
            tray: Arc::new(macos::MacOsTrayAdapter::with_mode(headless)),
            devices: Arc::new(macos::MacOsDeviceMonitor::new()),
            permissions: Arc::new(macos::MacOsPermissions::new()),
            platform_name: "macos",
        };
    }

    #[cfg(target_os = "windows")]
    {
        let secrets: Arc<dyn SecretStore> = if use_file_secrets {
            Arc::new(FileSecretStore::new(state_dir.join(".secrets")))
        } else {
            Arc::new(windows::WindowsCredentialStore::new(format!("MemoBatonDesktop{suffix}")))
        };
        return PlatformBundle {
            secrets,
            autostart: Arc::new(windows::WindowsRunAutostart::for_profile(&suffix, &args)),
            tray: Arc::new(windows::WindowsTrayAdapter::with_mode(headless)),
            devices: Arc::new(windows::WindowsDeviceMonitor::new()),
            permissions: Arc::new(windows::WindowsPermissions::new()),
            platform_name: "windows",
        };
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = (use_file_secrets, headless);
        PlatformBundle {
            secrets: Arc::new(FileSecretStore::new(state_dir.join(".secrets"))),
            autostart: Arc::new(InMemoryAutostart::default()),
            tray: Arc::new(InMemoryTray::default()),
            devices: Arc::new(InMemoryDeviceMonitor::default()),
            permissions: Arc::new(InMemoryPermissions::default()),
            platform_name: "unix-fallback",
        }
    }
}

/// Show (or lazily create) the lightweight native WebView control panel window.
pub fn show_panel_window(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        return macos::show_panel_window(url);
    }
    #[cfg(target_os = "windows")]
    {
        return windows::show_panel_window(url);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = url;
        Err("control panel window unsupported on this platform".into())
    }
}

/// Open a loopback or validated URL in the OS default browser.
pub fn open_in_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        return macos::open_browser(url);
    }
    #[cfg(target_os = "windows")]
    {
        return windows::open_browser(url);
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("failed to launch browser: {e}"))
    }
}
pub mod dialog;
