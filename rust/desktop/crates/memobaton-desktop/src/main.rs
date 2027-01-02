#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod control;
mod platform;
mod shortcuts;
mod voice;
mod web_host;

use platform::dialog::{ask, tell};

use clap::{Args, Parser, Subcommand};
use control::{
    build_control_router, remove_control_files, send_control_command, write_control_files,
    ControlCommand, ControlState,
};
use memobaton_desktop_core::config::{
    credential_fingerprint, DesktopConfig, TargetBinding, TargetMode, TargetStatus,
};
use memobaton_desktop_core::controller::{ControllerError, DesktopController};
use memobaton_desktop_core::pairing::{pair_local_cli, preview_pairing_link};
use memobaton_desktop_core::platform::{SecretStore, TrayAction};
use memobaton_desktop_core::queue::{QueueConfig, RecordingQueue};
use memobaton_desktop_core::server::{locate_server_binary, locate_web_dist, LocalServerConfig};
use serde_json::json;
use std::collections::HashMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "memobaton-desktop",
    about = "MemoBaton cross-platform native desktop host (macOS & Windows)"
)]
struct Cli {
    /// Desktop host state directory (config, queue journal, offline PCM chunks).
    #[arg(long)]
    home: Option<PathBuf>,

    /// Explicit path to bundled `memobaton-server` binary.
    #[arg(long)]
    server_bin: Option<PathBuf>,

    /// Explicit path to bundled official `frontend/web/dist` (`web-dist/`) directory.
    #[arg(long)]
    web_dir: Option<PathBuf>,

    /// Use `0o600` file-backed secret store instead of OS Keychain / Credential Manager.
    #[arg(long, default_value_t = false)]
    file_secrets: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Clone, Args)]
struct StartArgs {
    #[arg(long, default_value_t = 8766)]
    port: u16,
    #[arg(long, default_value_t = 0)]
    web_port: u16,
    #[arg(long, default_value_t = 0)]
    control_port: u16,
    #[arg(long, default_value_t = 5)]
    queue_flush_interval_secs: u64,
    #[arg(long, default_value_t = false)]
    no_local_server: bool,
    #[arg(long, default_value_t = false)]
    open_browser: bool,
    /// Run without initializing native OS tray/menu bar UI (for CLI, SSH, and CI).
    #[arg(long, default_value_t = false)]
    headless: bool,
}

impl Default for StartArgs {
    fn default() -> Self {
        Self {
            port: 8766,
            web_port: 0,
            control_port: 0,
            queue_flush_interval_secs: 5,
            no_local_server: false,
            open_browser: false,
            headless: false,
        }
    }
}

fn default_start_args_for_launch(_is_implicit: bool) -> StartArgs {
    StartArgs {
        open_browser: false,
        ..StartArgs::default()
    }
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start desktop host daemon (local Memo Core server if enabled + bundled Web UI + capture + queue worker).
    Start(StartArgs),
    /// Show desktop host mode, target binding (no secrets), and offline queue status.
    Status {
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Pair with the local `memobaton-server` using `pair-local --json` (stores tokens securely, never logs secrets).
    PairLocal {
        #[arg(long, default_value_t = 8766)]
        port: u16,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Preview or claim a remote one-time `#pair=` link.
    PairRemote {
        /// Full one-time link containing `#pair=<secret>`.
        url: String,
        #[arg(long, default_value_t = false)]
        preview_only: bool,
        #[arg(long)]
        device_name: Option<String>,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Toggle local microphone recording flag (independent of local server & browser window).
    Record {
        #[arg(value_parser = ["start", "pause", "resume", "stop"])]
        action: String,
    },
    /// Switch active operating mode: `local` (enable local server) or `remote` (stop local server, remote-only).
    Mode {
        #[arg(value_parser = ["local", "remote"])]
        mode: String,
    },
    /// Open the bundled or configured Web UI in the OS default browser.
    OpenWeb {
        #[arg(long)]
        url: Option<String>,
    },
    /// Inspect or flush the persistent offline recording queue.
    Queue {
        #[arg(value_parser = ["status", "flush"])]
        action: String,
        #[arg(long, default_value_t = false)]
        json: bool,
    },
    /// Enable or disable OS launch-at-login autostart.
    Autostart {
        #[arg(value_parser = ["enable", "disable", "status"])]
        action: String,
    },
}

/// Strip macOS Finder `-psn_*` launch arguments before `clap` parses argv.
fn filter_launch_args<I, T>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    args.into_iter()
        .enumerate()
        .filter_map(|(idx, raw)| {
            let s: OsString = raw.into();
            if idx > 0 {
                if let Some(text) = s.to_str() {
                    if text.starts_with("-psn_") {
                        return None;
                    }
                }
            }
            Some(s)
        })
        .collect()
}

fn resolve_home_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Some(v) = std::env::var_os("MEMOBATON_DESKTOP_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(v);
    }
    if let Some(v) = std::env::var_os("MEMOPHIN_DESKTOP_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(v);
    }
    default_home_dir()
}

fn default_home_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            let base = PathBuf::from(home).join("Library/Application Support");
            return base.join("MemoBaton");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("LOCALAPPDATA") {
            let base = PathBuf::from(appdata);
            return base.join("MemoBaton");
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let base = PathBuf::from(home);
        return base.join(".memobaton-desktop");
    }
    PathBuf::from("./memobaton-desktop-state")
}

fn config_path(home: &Path) -> PathBuf {
    home.join("desktop.json")
}

fn read_config(home: &Path, port: u16) -> Result<DesktopConfig, Box<dyn std::error::Error>> {
    let path = config_path(home);
    if path.try_exists()? {
        Ok(DesktopConfig::load(&path)?)
    } else {
        Ok(DesktopConfig::new(home.to_path_buf(), port))
    }
}

fn load_or_default(home: &Path, default_port: u16) -> DesktopConfig {
    let p = config_path(home);
    DesktopConfig::load(&p).unwrap_or_else(|_| DesktopConfig::new(home.to_path_buf(), default_port))
}

/// Serialize the profile's read / credential update / atomic config replacement
/// across the host and CLI processes. Lock a stable file, not desktop.json,
/// whose handle would refer to the old file after a rename.
fn lock_profile(home: &Path) -> std::io::Result<std::fs::File> {
    std::fs::create_dir_all(home)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(home.join("desktop.lock"))?;
    lock.lock()?;
    Ok(lock)
}

fn locked_config(
    home: &Path,
    port: u16,
) -> Result<(std::fs::File, DesktopConfig), Box<dyn std::error::Error>> {
    let lock = lock_profile(home)?;
    Ok((lock, read_config(home, port)?))
}

/// Reload `desktop.json` from disk before mutating a single field so concurrent
/// `pair-local` / `pair-remote` updates to `active_target` are never overwritten by stale state.
fn update_config_flag(
    home: &Path,
    default_port: u16,
    mutate: impl FnOnce(&mut DesktopConfig),
) -> Result<DesktopConfig, Box<dyn std::error::Error>> {
    let (_lock, mut fresh) = locked_config(home, default_port)?;
    mutate(&mut fresh);
    fresh.save(&config_path(home))?;
    Ok(fresh)
}

/// Reload `active_target` from `desktop.json` into the live controller if it changed.
fn sync_target_from_disk(
    home: &Path,
    default_port: u16,
    controller: &DesktopController,
) -> Option<TargetBinding> {
    let fresh = read_config(home, default_port).ok()?;
    controller.sync_saved_remote(fresh.last_remote.clone());
    if let Some(target) = fresh.active_target.clone() {
        if controller.active_target().as_ref() != Some(&target) {
            if let Err(e) = controller.switch_target(target.clone(), now_ms()) {
                tracing::warn!(error = %e, "failed reloading active_target into controller");
                return None;
            } else {
                tracing::info!(
                    target_url = %target.server_url,
                    instance_id = %target.instance_id,
                    "reloaded active_target from disk"
                );
            }
        }
        return Some(target);
    }
    controller.active_target()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn tray_action_to_command(action: TrayAction) -> ControlCommand {
    match action {
        TrayAction::PauseResume => ControlCommand::PauseResume,
        TrayAction::VoiceSample => ControlCommand::VoiceSample,
        TrayAction::Microphone => ControlCommand::Microphone,
        TrayAction::PairRemote => ControlCommand::PairRemote,
        TrayAction::LastRemote => ControlCommand::LastRemote,
        TrayAction::Autostart => ControlCommand::Autostart,
        TrayAction::Connection => ControlCommand::Connection,
        TrayAction::ManageQueue => ControlCommand::ManageQueue,
        TrayAction::ToggleRecording => ControlCommand::RecordToggle,
        TrayAction::SwitchToLocal => ControlCommand::ModeLocal,
        TrayAction::SwitchToRemote => ControlCommand::StopServer,
        TrayAction::OpenWeb => ControlCommand::OpenWeb,
        TrayAction::ShowPanel => ControlCommand::ShowPanel,
        TrayAction::FlushQueue => ControlCommand::FlushQueue,
        TrayAction::Quit => ControlCommand::Quit,
    }
}

async fn start_local_server_and_web_host(
    controller: &DesktopController,
    cfg: &DesktopConfig,
    server_bin_override: Option<&Path>,
    web_dir: Option<PathBuf>,
    port: u16,
    web_port: u16,
    desktop_control_url: Option<String>,
    desktop_control_token_file: Option<PathBuf>,
) -> Result<String, Box<dyn std::error::Error>> {
    let server_bin = locate_server_binary(server_bin_override).ok_or(
        "memobaton-server binary not found (set --server-bin or bundle next to memobaton-desktop)",
    )?;
    let bind_host = if cfg.local_server_lan_enabled {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    };
    let srv_status = controller
        .start_local_server(LocalServerConfig {
            binary_path: server_bin,
            data_dir: cfg.local_data_dir.clone(),
            host: bind_host.to_string(),
            port,
            require_token: true,
            web_dir: web_dir.clone(),
            desktop_control_url,
            desktop_control_token_file,
        })
        .await?;
    tracing::info!(
        url = ?srv_status.url,
        instance_id = ?srv_status.instance_id,
        native_web_dir = srv_status.native_web_dir_supported,
        "local memobaton-server ready"
    );

    if let (Some(wdir), false) = (web_dir, srv_status.native_web_dir_supported) {
        let backend = srv_status
            .url
            .clone()
            .unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
        let router = web_host::build_web_host_router(wdir, backend);
        let bind_addr: SocketAddr = format!("127.0.0.1:{web_port}").parse()?;
        let listener = tokio::net::TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;
        let web_url = format!("http://{local_addr}");
        tracing::info!(url = %web_url, "serving bundled web-dist over loopback");
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        return Ok(web_url);
    }

    Ok(srv_status
        .url
        .unwrap_or_else(|| format!("http://127.0.0.1:{port}")))
}

fn local_target_needs_pairing(cfg: &DesktopConfig, secrets: &dyn SecretStore) -> bool {
    match &cfg.active_target {
        None => true,
        Some(t) if t.mode == TargetMode::Local && t.managed_local => {
            let has_rec = secrets
                .get(&t.recording_secret_ref)
                .ok()
                .flatten()
                .is_some_and(|s| {
                    !s.is_empty() && credential_fingerprint(&s) == t.credential_fingerprint
                });
            let has_console = t
                .console_secret_ref
                .as_deref()
                .is_none_or(|r| secrets.get(r).ok().flatten().is_some_and(|s| !s.is_empty()));
            !(has_rec && has_console)
        }
        Some(_) => false,
    }
}

fn auto_pair_local_if_needed(
    cfg: &mut DesktopConfig,
    secrets: &dyn SecretStore,
    server_bin_override: Option<&Path>,
    platform_name: &'static str,
    port: u16,
) {
    let origin = format!("http://127.0.0.1:{port}");
    if cfg
        .active_target
        .as_ref()
        .is_some_and(|t| !t.managed_local || t.server_url != origin)
    {
        cfg.active_target = None;
    }
    if !local_target_needs_pairing(cfg, secrets) {
        return;
    }
    // Do not resume recording against a stale fingerprint if pairing fails.
    cfg.active_target = None;
    let Some(server_bin) = locate_server_binary(server_bin_override) else {
        tracing::warn!("auto-pair skipped: memobaton-server binary not found");
        return;
    };
    let existing_console = secrets
        .get("local:console")
        .ok()
        .flatten()
        .filter(|s| !s.is_empty());
    let existing_rec = secrets
        .get("local:recording")
        .ok()
        .flatten()
        .filter(|s| !s.is_empty());
    match pair_local_cli(
        &server_bin,
        &cfg.local_data_dir,
        existing_console.as_deref(),
        existing_rec.as_deref(),
    ) {
        Ok(res) => {
            if let Err(e) = secrets.set("local:console", res.console_token.expose()) {
                tracing::warn!(error = %e, "failed storing auto-paired console token");
                return;
            }
            if let Err(e) = secrets.set("local:recording", res.recording_token.expose()) {
                tracing::warn!(error = %e, "failed storing auto-paired recording token");
                return;
            }
            let fp = credential_fingerprint(res.recording_token.expose());
            let target = TargetBinding {
                mode: TargetMode::Local,
                server_url: format!("http://127.0.0.1:{port}"),
                instance_id: res.instance_id.clone(),
                credential_fingerprint: fp.clone(),
                device_name: format!("desktop-{platform_name}"),
                recording_secret_ref: "local:recording".to_string(),
                console_secret_ref: Some("local:console".to_string()),
                managed_local: true,
                hub_name: None,
            };
            cfg.active_target = Some(target);
            tracing::info!(
                instance_id = %res.instance_id,
                credential_fingerprint = %fp,
                "auto-paired with local memobaton-server"
            );
        }
        Err(e) => {
            tracing::warn!(error = %e, "auto-pair with local memobaton-server failed");
        }
    }
}

fn try_start_recording(
    controller: &DesktopController,
    capture_error: &Arc<Mutex<Option<String>>>,
) -> bool {
    match controller.start_recording() {
        Ok(session_id) => {
            *capture_error.lock().unwrap() = None;
            tracing::info!(session_id = %session_id, "microphone capture started");
            true
        }
        Err(ControllerError::MicPermissionDenied(perm)) => {
            let msg = format!("microphone permission not granted ({perm:?})");
            *capture_error.lock().unwrap() = Some(msg.clone());
            tracing::warn!(error = %msg, "recording unavailable; continuing without mic capture");
            false
        }
        Err(ControllerError::NoActiveTarget) => {
            let msg = "no recording target paired; pair local or remote first".to_string();
            *capture_error.lock().unwrap() = Some(msg.clone());
            tracing::warn!(error = %msg, "recording deferred until paired");
            false
        }
        Err(err) => {
            let msg = err.to_string();
            *capture_error.lock().unwrap() = Some(msg.clone());
            tracing::warn!(error = %msg, "recording unavailable; continuing without mic capture");
            false
        }
    }
}

async fn notify_backend_recording_prepare(target: TargetBinding, secrets: Arc<dyn SecretStore>) {
    let Some(token) = secrets
        .get(&target.recording_secret_ref)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    if credential_fingerprint(&token) != target.credential_fingerprint {
        return;
    }
    let client = match memobaton_desktop_core::config::http_client_builder_for_url(&target.server_url)
        .timeout(Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            tracing::debug!(error = %err, "recording prepare client build failed");
            return;
        }
    };
    let base = target.server_url.trim_end_matches('/');
    // Preflight /api/instance anonymously before sending the recording bearer token.
    if !target.instance_id.trim().is_empty() {
        let probe = format!("{base}/api/instance");
        let ok = match client.get(&probe).send().await {
            Ok(resp) if resp.status().is_success() => resp
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|v| v.get("instance_id").and_then(|id| id.as_str()).map(str::to_string))
                .is_some_and(|id| id == target.instance_id.trim()),
            _ => false,
        };
        if !ok {
            tracing::debug!("recording prepare skipped: instance preflight mismatch or unreachable");
            return;
        }
    }
    let endpoint = format!("{base}/api/recordings/prepare");
    let mut req = client.post(&endpoint).bearer_auth(&token);
    if !target.instance_id.trim().is_empty() {
        req = req.header("X-MemoBaton-Instance-Id", target.instance_id.trim());
    }
    match req.send().await {
        Ok(resp) if resp.status().is_success() => {
            tracing::debug!(status = %resp.status(), "backend recording prepare triggered");
        }
        Ok(resp) => {
            tracing::debug!(status = %resp.status(), "backend recording prepare returned non-success");
        }
        Err(err) => {
            tracing::debug!(error = %err, "backend recording prepare unreachable");
        }
    }
}

fn spawn_recording_prepare_if_paired(
    controller: &DesktopController,
    secrets: &Arc<dyn SecretStore>,
) {
    if let Some(target) = controller.active_target() {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(notify_backend_recording_prepare(
                target,
                Arc::clone(secrets),
            ));
        }
    }
}

fn handle_record_start_command(
    home: &Path,
    port: u16,
    controller: &DesktopController,
    capture_error: &Arc<Mutex<Option<String>>>,
    secrets: &Arc<dyn SecretStore>,
) -> bool {
    if sync_target_from_disk(home, port, controller).is_none() {
        *capture_error.lock().unwrap() = Some("请先检查连接配置并配对后端".into());
        return false;
    }
    if controller.is_recording_active() {
        return true;
    }
    let started = try_start_recording(controller, capture_error);
    if started {
        let _ = update_config_flag(home, port, |c| {
            c.recording_enabled = true;
        });
        spawn_recording_prepare_if_paired(controller, secrets);
    } else {
        let _ = update_config_flag(home, port, |c| {
            c.recording_enabled = false;
        });
    }
    started
}

async fn probe_all_remotes_once(
    home: &Path,
    port: u16,
    controller: &DesktopController,
    secrets: &Arc<dyn SecretStore>,
    remote_health: &Arc<Mutex<HashMap<String, String>>>,
) {
    let remotes: Vec<TargetBinding> = load_or_default(home, port)
        .all_saved_remotes()
        .into_iter()
        .filter(|r| !r.managed_local)
        .collect();
    let mut results: HashMap<String, String> = HashMap::with_capacity(remotes.len());
    let mut updates: Vec<(String, String, String)> = Vec::new();
    for remote in remotes {
        let secret_ref = remote
            .console_secret_ref
            .as_deref()
            .unwrap_or(&remote.recording_secret_ref);
        let status = match secrets.get(secret_ref) {
            Ok(Some(token)) if !token.trim().is_empty() => {
                match memobaton_desktop_core::probe_remote_hub(&remote.server_url, &token).await {
                    memobaton_desktop_core::HubProbeResult::Online { hub_name } => {
                        if let Some(name) = hub_name {
                            if remote.hub_name.as_deref() != Some(name.as_str()) {
                                updates.push((
                                    remote.instance_id.clone(),
                                    remote.server_url.clone(),
                                    name,
                                ));
                            }
                        }
                        "online"
                    }
                    memobaton_desktop_core::HubProbeResult::Unauthorized => "unauthorized",
                    memobaton_desktop_core::HubProbeResult::Offline => "offline",
                }
            }
            _ => "unauthorized",
        };
        results.insert(remote.credential_fingerprint, status.to_string());
    }
    *remote_health.lock().unwrap() = results;

    if updates.is_empty() {
        return;
    }
    if let Ok((_lock, mut cfg)) = locked_config(home, port) {
        let mut changed = false;
        for (inst, url, name) in &updates {
            for slot in [&mut cfg.active_target, &mut cfg.last_remote] {
                if let Some(t) = slot.as_mut() {
                    if !t.managed_local
                        && t.instance_id == *inst
                        && t.server_url == *url
                        && t.hub_name.as_deref() != Some(name.as_str())
                    {
                        t.hub_name = Some(name.clone());
                        changed = true;
                    }
                }
            }
            for t in &mut cfg.saved_remotes {
                if !t.managed_local
                    && t.instance_id == *inst
                    && t.server_url == *url
                    && t.hub_name.as_deref() != Some(name.as_str())
                {
                    t.hub_name = Some(name.clone());
                    changed = true;
                }
            }
        }
        if changed {
            let _ = cfg.save(&config_path(home));
            sync_target_from_disk(home, port, controller);
        }
    }
}

fn spawn_probe_remotes(
    home: PathBuf,
    port: u16,
    controller: Arc<DesktopController>,
    secrets: Arc<dyn SecretStore>,
    remote_health: Arc<Mutex<HashMap<String, String>>>,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        probe_all_remotes_once(&home, port, &controller, &secrets, &remote_health).await;
    });
}

async fn build_console_open_url(
    web_url: &str,
    active_target: Option<&TargetBinding>,
    secrets: &dyn SecretStore,
    is_local: bool,
) -> String {
    let base = web_url.trim_end_matches('/');
    let (token_opt, endpoint, timeout_secs) = if is_local && memobaton_desktop_core::is_loopback_url(web_url) {
        (
            secrets
                .get("local:console")
                .ok()
                .flatten()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            format!("{base}/api/admin/console-launch-ticket"),
            2u64,
        )
    } else if !is_local && base.starts_with("https://") {
        let secret_ref = active_target
            .filter(|t| !t.managed_local && t.server_url.trim_end_matches('/') == base)
            .map(|t| {
                t.console_secret_ref
                    .as_deref()
                    .unwrap_or(&t.recording_secret_ref)
            });
        let tok = secret_ref
            .and_then(|r| secrets.get(r).ok().flatten())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        (tok, format!("{base}/api/admin/remote-console-ticket"), 4u64)
    } else {
        return web_url.to_string();
    };
    let Some(token) = token_opt else {
        return web_url.to_string();
    };
    let client = match reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(timeout_secs))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(_) => return web_url.to_string(),
    };
    let resp = match client
        .post(&endpoint)
        .bearer_auth(&token)
        .header("X-MemoBaton-Admin", "1")
        .send()
        .await
    {
        Ok(r) if r.status() == reqwest::StatusCode::OK => r,
        _ => return web_url.to_string(),
    };
    let Ok(body) = resp.json::<serde_json::Value>().await else {
        return web_url.to_string();
    };
    match body.get("ticket").and_then(|v| v.as_str()).map(str::trim) {
        Some(ticket) if !ticket.is_empty() => format!("{base}/#launch={ticket}"),
        _ => web_url.to_string(),
    }
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = match signal(SignalKind::terminate()) {
            Ok(s) => Some(s),
            Err(_) => None,
        };
        if let Some(ref mut term) = sigterm {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(all(windows, not(debug_assertions)))]
    platform::windows::attach_parent_console();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse_from(filter_launch_args(std::env::args_os()));
    let command = cli
        .command
        .unwrap_or_else(|| Commands::Start(default_start_args_for_launch(true)));
    let home = resolve_home_dir(cli.home.as_deref());
    std::fs::create_dir_all(&home)?;

    let headless = match &command {
        Commands::Start(args) => args.headless,
        _ => true,
    };
    let bundle = platform::default_platform_bundle(&home, cli.file_secrets, headless);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    rt.block_on(async move {
        match command {
            Commands::Start(StartArgs {
                port,
                web_port,
                control_port,
                queue_flush_interval_secs,
                no_local_server,
                open_browser,
                headless,
            }) => {
                if control::control_paths(&home).0.is_file()
                    && (send_control_command(&home, "/control/show-panel", json!({})).await
                        || send_control_command(&home, "/control/open-web", json!({})).await)
                {
                    tracing::info!(
                        "existing memobaton-desktop daemon is running; requested panel/console open"
                    );
                    return Ok(());
                }

                let mut cfg = read_config(&home, port)?;
                cfg.local_server_port = port;
                let run_local = cfg.local_server_enabled && !no_local_server;
                let keep_remote = cfg.active_target.as_ref().is_some_and(|t| {
                    t.mode == TargetMode::Remote && !t.managed_local && t.credential_is_paired()
                });
                if run_local && !keep_remote {
                    // Bind the controller only after loading the post-startup credentials.
                    cfg.active_target = None;
                }
                let web_dir = locate_web_dist(cli.web_dir.as_deref());
                let preferred_mic = cfg.recording.preferred_mic_device.clone();

                let mut qcfg = QueueConfig::new(home.join("queue"));
                qcfg.max_bytes = cfg.recording.max_queue_bytes;
                let queue = Arc::new(RecordingQueue::open(qcfg)?);
                let mic = platform::default_capture_source(preferred_mic);

                let controller = Arc::new(DesktopController::new(
                    cfg.clone(),
                    queue.clone(),
                    bundle.secrets.clone(),
                    bundle.autostart.clone(),
                    bundle.tray.clone(),
                    bundle.devices.clone(),
                    bundle.permissions.clone(),
                    mic,
                ));

                let initial_web_url = cfg
                    .active_target
                    .as_ref()
                    .map(|t| t.server_url.clone())
                    .unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
                let active_web_url = Arc::new(Mutex::new(initial_web_url));
                let capture_error = Arc::new(Mutex::new(None::<String>));

                let (cmd_tx, mut cmd_rx) = mpsc::channel::<ControlCommand>(32);
                let control_bind: SocketAddr = format!("127.0.0.1:{control_port}").parse()?;
                let control_listener = tokio::net::TcpListener::bind(control_bind).await?;
                let control_addr = control_listener.local_addr()?;
                let control_url = format!("http://{control_addr}");
                let control_token = write_control_files(&home, &control_url)?;
                let control_token_file = home.join(control::CONTROL_TOKEN_FILE);
                let updater = Arc::new(tokio::sync::Mutex::new(
                    memobaton_desktop_core::updater::DesktopUpdaterState::default(),
                ));

                if run_local {
                    let url = start_local_server_and_web_host(
                        &controller,
                        &cfg,
                        cli.server_bin.as_deref(),
                        web_dir.clone(),
                        port,
                        web_port,
                        Some(control_url.clone()),
                        Some(control_token_file.clone()),
                    )
                    .await?;
                    *active_web_url.lock().unwrap() = url;
                } else {
                    tracing::info!("starting in remote-only/browse mode (local server stopped)");
                }

                // A concurrent pair-local can replace both credentials while the server
                // is starting. Never publish the snapshot from before that await.
                let (profile_lock, mut cfg) = locked_config(&home, port)?;
                cfg.local_server_port = port;
                let active_is_remote = cfg.active_target.as_ref().is_some_and(|t| {
                    t.mode == TargetMode::Remote && !t.managed_local && t.credential_is_paired()
                });
                if run_local && cfg.local_server_enabled {
                    if !active_is_remote {
                        auto_pair_local_if_needed(
                            &mut cfg,
                            bundle.secrets.as_ref(),
                            cli.server_bin.as_deref(),
                            bundle.platform_name,
                            port,
                        );
                    }
                } else if run_local {
                    controller.stop_local_server()?;
                }
                controller.sync_saved_remote(cfg.last_remote.clone());
                if let Some(target) = cfg.active_target.as_ref() {
                    if controller.active_target().as_ref() != Some(target) {
                        controller.set_target(target.clone())?;
                    }
                    if !target.managed_local {
                        *active_web_url.lock().unwrap() = target.server_url.clone();
                    }
                }
                cfg.save(&config_path(&home))?;
                drop(profile_lock);

                if cfg.recording_enabled && controller.active_target().is_some() {
                    let started = try_start_recording(&controller, &capture_error);
                    if started {
                        spawn_recording_prepare_if_paired(&controller, &bundle.secrets);
                    } else {
                        update_config_flag(&home, port, |c| c.recording_enabled = false)?;
                    }
                }

                controller.sync_tray();

                let panel_url = format!("{control_url}/panel#token={control_token}");
                let voice_panel = Arc::new(voice::PanelVoiceManager::new());
                let remote_health: Arc<Mutex<HashMap<String, String>>> =
                    Arc::new(Mutex::new(HashMap::new()));
                let control_router = build_control_router(ControlState {
                    controller: controller.clone(),
                    cmd_tx: cmd_tx.clone(),
                    token: control_token,
                    platform_name: bundle.platform_name,
                    headless,
                    capture_error: capture_error.clone(),
                    active_web_url: active_web_url.clone(),
                    home: home.clone(),
                    port,
                    secrets: bundle.secrets.clone(),
                    voice_panel,
                    remote_health: remote_health.clone(),
                    updater: updater.clone(),
                });
                let control_task = tokio::spawn(async move {
                    let _ = axum::serve(control_listener, control_router).await;
                });
                // Pairing completed between publication and control readiness
                // cannot have delivered ReloadTarget. Reconcile that window once.
                sync_target_from_disk(&home, port, &controller);
                spawn_probe_remotes(
                    home.clone(),
                    port,
                    controller.clone(),
                    bundle.secrets.clone(),
                    remote_health.clone(),
                );
                tracing::info!(url = %control_url, headless, "runtime control endpoint ready");

                if !headless && !open_browser {
                    let _ = cmd_tx.try_send(ControlCommand::ShowPanel);
                } else if open_browser {
                    let web_url = active_web_url.lock().unwrap().clone();
                    let active_target = controller.active_target();
                    let is_local = controller.is_local_server_running()
                        && active_target.as_ref().is_some_and(|t| t.managed_local);
                    let url = build_console_open_url(
                        &web_url,
                        active_target.as_ref(),
                        bundle.secrets.as_ref(),
                        is_local,
                    )
                    .await;
                    if let Err(e) = platform::open_in_browser(&url) {
                        tracing::warn!(error = %e, "could not open default browser");
                    }
                }

                // Periodic capture pump & device-event task.
                let (stop_bg_tx, mut stop_bg_rx_cap) = tokio::sync::watch::channel(false);
                let mut stop_bg_rx_flush = stop_bg_tx.subscribe();
                let mut stop_bg_rx_probe = stop_bg_tx.subscribe();

                let probe_home = home.clone();
                let probe_ctrl = controller.clone();
                let probe_secrets = bundle.secrets.clone();
                let probe_health = remote_health.clone();
                let probe_task = tokio::spawn(async move {
                    let mut tick = tokio::time::interval(Duration::from_secs(15));
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    tick.tick().await; // skip immediate first tick; startup already probes
                    loop {
                        tokio::select! {
                            _ = stop_bg_rx_probe.changed() => {
                                if *stop_bg_rx_probe.borrow() {
                                    break;
                                }
                            }
                            _ = tick.tick() => {
                                probe_all_remotes_once(
                                    &probe_home,
                                    port,
                                    &probe_ctrl,
                                    &probe_secrets,
                                    &probe_health,
                                )
                                .await;
                            }
                        }
                    }
                });

                let cap_ctrl = controller.clone();
                let cap_err_slot = capture_error.clone();
                let cap_home = home.clone();
                let cap_task = tokio::spawn(async move {
                    let mut next_device_poll = tokio::time::Instant::now();
                    let mut tick = tokio::time::interval(Duration::from_millis(100));
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        tokio::select! {
                            _ = stop_bg_rx_cap.changed() => {
                                if *stop_bg_rx_cap.borrow() {
                                    break;
                                }
                            }
                            _ = tick.tick() => {
                                let now = now_ms();
                                if !cap_ctrl.is_recording_active() { continue; }
                                let poll = if tokio::time::Instant::now() >= next_device_poll {
                                    next_device_poll = tokio::time::Instant::now()+Duration::from_secs(1);
                                    cap_ctrl.handle_device_events(now).map(|_| ())
                                } else { Ok(()) };
                                if cap_ctrl.is_recording_active() {
                                    if let Err(e) = poll.and_then(|_| cap_ctrl.pump_capture(now)) {
                                        let msg = e.to_string();
                                        *cap_err_slot.lock().unwrap() = Some(msg.clone());
                                        if cap_ctrl.is_recording_active() {
                                            let _ = cap_ctrl.interrupt_capture(now);
                                        }
                                        let _ = update_config_flag(&cap_home,port,|c| c.recording_enabled=false);
                                        if !headless {
                                            let warning=format!("日常录音已暂停，请检查麦克风和可用磁盘空间。\n{msg}");
                                            tokio::spawn(async move{tell(&warning).await;});
                                        }
                                        tracing::warn!(error = %msg, "capture pump error");
                                    }
                                }
                            }
                        }
                    }
                });

                // Periodic offline queue flush worker (strict target isolation & backoff in RecordingQueue).
                let flush_secs = queue_flush_interval_secs.max(1);
                let flush_ctrl = controller.clone();
                let flush_now = Arc::new(tokio::sync::Notify::new());
                let wake = flush_now.clone();
                let flush_task = tokio::spawn(async move {
                    let mut tick = tokio::time::interval(Duration::from_secs(flush_secs));
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    loop {
                        tokio::select! {
                            _ = stop_bg_rx_flush.changed() => {
                                if *stop_bg_rx_flush.borrow() {
                                    break;
                                }
                            }
                            _ = tick.tick() => {}
                            _ = wake.notified() => {}
                        }
                        match flush_ctrl.flush_due_queue(now_ms()).await {
                            Ok(None) => continue,
                            Ok(Some(out)) => {
                                if out.uploaded > 0 || out.failed_archived > 0 || out.paused_reason.is_some() {
                                    tracing::info!(
                                        uploaded = out.uploaded,
                                        failed = out.failed_archived,
                                        remaining = out.remaining,
                                        paused = ?out.paused_reason,
                                        "queue flush cycle finished"
                                    );
                                }
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "queue flush error");
                            }
                        }
                    }
                });

                let shutdown_tx = cmd_tx.clone();
                let sig_task = tokio::spawn(async move {
                    wait_for_shutdown_signal().await;
                    let _ = shutdown_tx.send(ControlCommand::Quit).await;
                });

                let mut prompt: Option<tokio::task::JoinHandle<()>> = None;
                let mut ui_tick = tokio::time::interval(Duration::from_millis(50));
                ui_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

                loop {
                    let cmd = if headless {
                        match cmd_rx.recv().await {
                            Some(c) => c,
                            None => ControlCommand::Quit,
                        }
                    } else {
                        bundle.tray.pump_events();
                        for action in bundle.tray.poll_actions() {
                            let _ = cmd_tx.try_send(tray_action_to_command(action));
                        }
                        tokio::select! {
                            maybe_cmd = cmd_rx.recv() => {
                                match maybe_cmd {
                                    Some(c) => c,
                                    None => ControlCommand::Quit,
                                }
                            }
                            _ = ui_tick.tick() => continue,
                        }
                    };

                    let paused = controller
                        .snapshot()
                        .is_ok_and(|s| s.recording.paused || s.recording.voice_active);
                    let cmd = match cmd {
                        ControlCommand::PauseResume if paused => ControlCommand::RecordStart,
                        ControlCommand::PauseResume => ControlCommand::RecordPause,
                        ControlCommand::RecordToggle if paused || controller.is_recording_active() => {
                            ControlCommand::RecordStop
                        }
                        ControlCommand::RecordToggle => ControlCommand::RecordStart,
                        cmd => cmd,
                    };
                    if let Some(task) = prompt.as_mut() {
                        if task.is_finished() {
                            prompt.take();
                        } else if matches!(
                            cmd,
                            ControlCommand::Quit
                                | ControlCommand::RecordStop
                                | ControlCommand::RecordPause
                                | ControlCommand::ReloadTarget
                        ) {
                            task.abort();
                            let _ = task.await;
                            prompt.take();
                        } else if !matches!(cmd, ControlCommand::OpenWeb | ControlCommand::FlushQueue) {
                            continue;
                        }
                    }
                    match cmd {
                        ControlCommand::VoiceSample
                        | ControlCommand::Microphone
                        | ControlCommand::PairRemote
                        | ControlCommand::ManageQueue
                        | ControlCommand::Connection => {
                            let pending_queue = queue.clone();
                            let ctrl = controller.clone();
                            let secrets = bundle.secrets.clone();
                            let dir = home.clone();
                            let tx = cmd_tx.clone();
                            let err = capture_error.lock().unwrap().clone();
                            prompt = Some(tokio::spawn(async move {
                                let result = match cmd {
                                    ControlCommand::VoiceSample => {
                                        let Ok(config) = read_config(&dir, port) else {
                                            tell("无法读取桌面连接配置，请检查后重试。").await;
                                            return;
                                        };
                                        if config.active_target != ctrl.active_target() {
                                            tell("连接正在切换，请稍后重试。").await;
                                            return;
                                        }
                                        voice::record(
                                            &ctrl,
                                            secrets.as_ref(),
                                            config.recording.preferred_mic_device,
                                        )
                                        .await
                                    }
                                    ControlCommand::Microphone => shortcuts::microphone(&ctrl, &dir, port).await,
                                    ControlCommand::ManageQueue => {
                                        shortcuts::manage_queue(&ctrl, &pending_queue).await;
                                        Ok(())
                                    }
                                    ControlCommand::Connection => {
                                        shortcuts::status(&ctrl, secrets.as_ref(), &dir, port, err).await;
                                        Ok(())
                                    }
                                    _ => {
                                        let url=ask("粘贴一次性授权链接。客户端链接在网页确认，不切换录音。仅上传链接会停止本机服务，后续录音发往所选中心。",&[],"pair").await;
                                        if url.is_empty() {
                                            return;
                                        }
                                        match shortcuts::pair(&dir, secrets.as_ref(), &url, None).await {
                                            Ok(shortcuts::PairOutcome::Console(link)) => {
                                                platform::open_in_browser(link.expose())
                                                    .map_err(|_| "请在浏览器中打开原配对链接".to_string())
                                            }
                                            Ok(shortcuts::PairOutcome::Recorder(_)) => {
                                                let _ = tx.send(ControlCommand::ReloadTarget).await;
                                                Ok(())
                                            }
                                            Err(e) => Err(e.to_string()),
                                        }
                                    }
                                };
                                if let Err(e) = result {
                                    tell(&e).await;
                                }
                            }));
                        }
                        ControlCommand::Autostart => {
                            let enabled = !bundle.autostart.is_enabled().unwrap_or(false);
                            if bundle.autostart.set_enabled(enabled).is_ok() {
                                let _ = update_config_flag(&home, port, |c| c.autostart_enabled = enabled);
                                controller.sync_tray();
                            } else {
                                tokio::spawn(tell("无法修改登录项，请检查系统设置。"));
                            }
                        }
                        ControlCommand::LastRemote => {
                            if let Some(target) = load_or_default(&home, port).last_remote {
                                if update_config_flag(&home, port, |c| {
                                    c.local_server_enabled = false;
                                    c.active_target = Some(target);
                                })
                                .is_ok()
                                {
                                    let _ = cmd_tx.try_send(ControlCommand::ReloadTarget);
                                }
                            } else {
                                tokio::spawn(tell("请先粘贴授权链接，连接远程后端。"));
                            }
                        }
                        ControlCommand::ReloadTarget => {
                            if let Some(target) = sync_target_from_disk(&home, port, &controller) {
                                if !target.managed_local && !load_or_default(&home, port).local_server_enabled {
                                    let _ = controller.stop_local_server();
                                }
                                *active_web_url.lock().unwrap() = target.server_url;
                                spawn_probe_remotes(
                                    home.clone(),
                                    port,
                                    controller.clone(),
                                    bundle.secrets.clone(),
                                    remote_health.clone(),
                                );
                                if controller.is_recording_active() {
                                    spawn_recording_prepare_if_paired(&controller, &bundle.secrets);
                                }
                            }
                        }
                        ControlCommand::RecordStart => {
                            let started = handle_record_start_command(
                                &home,
                                port,
                                &controller,
                                &capture_error,
                                &bundle.secrets,
                            );
                            if !started && !headless {
                                let err = capture_error.lock().unwrap().clone().unwrap_or_default();
                                tokio::spawn(async move {
                                    tell(&format!(
                                        "无法开始录音，请检查连接、所选麦克风和系统隐私权限。\n{err}"
                                    ))
                                    .await;
                                });
                            }
                        }
                        ControlCommand::RecordPause => {
                            *capture_error.lock().unwrap() = controller
                                .pause_recording(now_ms())
                                .err()
                                .map(|e| e.to_string());
                            let _ = update_config_flag(&home, port, |c| c.recording_enabled = false);
                            flush_now.notify_one();
                        }
                        ControlCommand::RecordStop => {
                            match controller.stop_recording(now_ms()) {
                                Ok(flushed) => {
                                    *capture_error.lock().unwrap() = None;
                                    tracing::info!(flushed, "microphone capture stopped and handle released");
                                }
                                Err(e) => {
                                    *capture_error.lock().unwrap() = Some(e.to_string());
                                    tracing::warn!(error = %e, "error stopping capture");
                                }
                            }
                            let _ = update_config_flag(&home, port, |c| {
                                c.recording_enabled = false;
                            });
                            flush_now.notify_one();
                            let has_deferred = updater
                                .lock()
                                .await
                                .status
                                .as_ref()
                                .is_some_and(|s| s.waiting_recording_stop);
                            if has_deferred {
                                let _ = cmd_tx.try_send(ControlCommand::InstallPreparedUpdate);
                            }
                        }
                        ControlCommand::InstallPreparedUpdate => {
                            let prepared = updater.lock().await.prepared.clone();
                            if let Some(prep) = prepared {
                                match memobaton_desktop_core::updater::spawn_installer_handoff(&prep) {
                                    Ok(()) => {
                                        tracing::info!(version = %prep.version, "installer handoff launched; exiting cleanly");
                                        let _ = cmd_tx.try_send(ControlCommand::Quit);
                                    }
                                    Err(err) => {
                                        let mut guard = updater.lock().await;
                                        let mut st = guard.snapshot();
                                        st.status = "error".into();
                                        st.waiting_recording_stop = false;
                                        st.error = Some(err.clone());
                                        guard.status = Some(st);
                                        tracing::warn!(error = %err, "failed to launch installer handoff");
                                    }
                                }
                            }
                        }
                        ControlCommand::RecordToggle | ControlCommand::PauseResume => unreachable!(),
                        ControlCommand::ModeLocal => {
                            let Ok(latest_cfg) = read_config(&home, port) else {
                                continue;
                            };
                            if !controller.is_local_server_running() {
                                match start_local_server_and_web_host(
                                    &controller,
                                    &latest_cfg,
                                    cli.server_bin.as_deref(),
                                    web_dir.clone(),
                                    port,
                                    web_port,
                                    Some(control_url.clone()),
                                    Some(control_token_file.clone()),
                                )
                                .await
                                {
                                    Ok(url) => {
                                        let Ok((_lock, mut latest_cfg)) = locked_config(&home, port) else {
                                            let _ = controller.stop_local_server();
                                            if !headless {
                                                tokio::spawn(tell("无法读取连接配置，已保留原连接。"));
                                            }
                                            continue;
                                        };
                                        *active_web_url.lock().unwrap() = url;
                                        latest_cfg.local_server_enabled = true;
                                        auto_pair_local_if_needed(
                                            &mut latest_cfg,
                                            bundle.secrets.as_ref(),
                                            cli.server_bin.as_deref(),
                                            bundle.platform_name,
                                            port,
                                        );
                                        if latest_cfg.active_target.is_some() {
                                            if let Err(error) = latest_cfg.save(&config_path(&home)) {
                                                tracing::warn!(%error, "failed saving local pairing");
                                                latest_cfg.active_target = None;
                                            }
                                        }
                                        controller.sync_saved_remote(latest_cfg.last_remote.clone());
                                        if let Some(target) = latest_cfg.active_target.as_ref() {
                                            if controller.active_target().as_ref() != Some(target) {
                                                let _ = controller.switch_target(target.clone(), now_ms());
                                            }
                                            if controller.is_recording_active() {
                                                spawn_recording_prepare_if_paired(&controller, &bundle.secrets);
                                            }
                                        } else {
                                            let _ = controller.stop_local_server();
                                            if let Some(active) = controller.active_target() {
                                                *active_web_url.lock().unwrap() = active.server_url;
                                            }
                                            if !headless {
                                                tokio::spawn(tell("本机配对失败，已保留原连接。"));
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        if !headless {
                                            tokio::spawn(tell("本机服务启动失败，请检查服务文件和端口占用。"));
                                        }
                                        tracing::warn!(error = %e, "failed switching to local server mode");
                                    }
                                }
                            }
                        }
                        ControlCommand::SelectRemote(fp) => {
                            if let Ok((_lock, mut cfg)) = locked_config(&home, port) {
                                if let Some(target) = cfg
                                    .all_saved_remotes()
                                    .into_iter()
                                    .find(|r| r.credential_fingerprint == fp)
                                {
                                    cfg.active_target = Some(target.clone());
                                    cfg.last_remote = Some(target.clone());
                                    if cfg.save(&config_path(&home)).is_ok() {
                                        let _ = controller.switch_target(target.clone(), now_ms());
                                        controller.sync_saved_remote(Some(target.clone()));
                                        *active_web_url.lock().unwrap() = target.server_url;
                                        spawn_probe_remotes(
                                            home.clone(),
                                            port,
                                            controller.clone(),
                                            bundle.secrets.clone(),
                                            remote_health.clone(),
                                        );
                                        if controller.is_recording_active() {
                                            spawn_recording_prepare_if_paired(&controller, &bundle.secrets);
                                        }
                                    }
                                }
                            }
                        }
                        ControlCommand::ShowPanel => {
                            if !headless {
                                if let Err(e) = platform::show_panel_window(&panel_url) {
                                    tracing::warn!(error = %e, "panel window unavailable; opening in browser");
                                    let _ = platform::open_in_browser(&panel_url);
                                }
                            }
                        }
                        ControlCommand::SetLanAccess(enabled) => {
                            if let Ok((_lock, mut latest_cfg)) = locked_config(&home, port) {
                                latest_cfg.local_server_lan_enabled = enabled;
                                if let Err(error) = latest_cfg.save(&config_path(&home)) {
                                    tracing::warn!(%error, "failed saving local_server_lan_enabled");
                                } else if controller.is_local_server_running() {
                                    match start_local_server_and_web_host(
                                        &controller,
                                        &latest_cfg,
                                        cli.server_bin.as_deref(),
                                        web_dir.clone(),
                                        port,
                                        web_port,
                                        Some(control_url.clone()),
                                        Some(control_token_file.clone()),
                                    )
                                    .await
                                    {
                                        Ok(url) => {
                                            *active_web_url.lock().unwrap() = url;
                                        }
                                        Err(e) => {
                                            tracing::warn!(error = %e, "failed restarting local server after LAN toggle");
                                        }
                                    }
                                }
                            }
                        }
                        ControlCommand::ModeRemote | ControlCommand::StopServer => {
                            if cmd == ControlCommand::ModeRemote {
                                let _ = update_config_flag(&home, port, |cfg| {
                                    cfg.local_server_enabled = false;
                                    if let Some(remote) = cfg.last_remote.clone() {
                                        cfg.active_target = Some(remote);
                                    }
                                });
                                sync_target_from_disk(&home, port, &controller);
                                if controller.is_recording_active() {
                                    spawn_recording_prepare_if_paired(&controller, &bundle.secrets);
                                }
                            }
                            let _ = controller.stop_local_server();
                            if cmd == ControlCommand::StopServer {
                                let _ = update_config_flag(&home, port, |c| c.local_server_enabled = false);
                            }
                            if let Some(target) = controller.active_target() {
                                *active_web_url.lock().unwrap() = target.server_url;
                            }
                            tracing::info!("local server stopped");
                        }
                        ControlCommand::FlushQueue => {
                            if controller.active_target().is_some() {
                                if let Err(e) = controller.flush_queue(now_ms()).await {
                                    tracing::warn!(error = %e, "manual queue flush error");
                                }
                            }
                        }
                        ControlCommand::OpenWeb => {
                            let web_url = active_web_url.lock().unwrap().clone();
                            let active_target = controller.active_target();
                            let is_local = controller.is_local_server_running()
                                && active_target.as_ref().is_some_and(|t| t.managed_local);
                            let url = build_console_open_url(
                                &web_url,
                                active_target.as_ref(),
                                bundle.secrets.as_ref(),
                                is_local,
                            )
                            .await;
                            if let Err(e) = platform::open_in_browser(&url) {
                                tracing::warn!(error = %e, "could not open default browser");
                            }
                        }
                        ControlCommand::Quit => {
                            tracing::info!("shutting down desktop host");
                            break;
                        }
                    }
                }

                // Clean shutdown: stop background workers, flush & release mic, stop server, tear down tray.
                let _ = stop_bg_tx.send(true);
                sig_task.abort();
                control_task.abort();
                let _ = cap_task.await;
                let _ = controller.pause_capture_for_shutdown(now_ms());
                flush_task.abort();
                let _ = flush_task.await;
                probe_task.abort();
                let _ = probe_task.await;
                let _ = controller.stop_local_server();
                remove_control_files(&home);
                bundle.tray.shutdown();
            }

            Commands::Status { json: as_json } => {
                let cfg = load_or_default(&home, 8766);
                let mut qcfg = QueueConfig::new(home.join("queue"));
                qcfg.max_bytes = cfg.recording.max_queue_bytes;
                let queue = RecordingQueue::open(qcfg)?;
                let qstatus = queue.status_for_target(cfg.active_target.as_ref())?;
                let autostart = bundle.autostart.is_enabled().unwrap_or(cfg.autostart_enabled);
                let server_bin = locate_server_binary(cli.server_bin.as_deref())
                    .map(|p| p.display().to_string());
                let web_dist = locate_web_dist(cli.web_dir.as_deref())
                    .map(|p| p.display().to_string());
                let daemon_running = control::control_paths(&home).0.is_file();
                let payload = json!({
                    "platform": bundle.platform_name,
                    "mode": cfg.mode(),
                    "daemon_running": daemon_running,
                    "local_server_enabled": cfg.local_server_enabled,
                    "local_server_port": cfg.local_server_port,
                    "recording_enabled": cfg.recording_enabled,
                    "autostart_enabled": autostart,
                    "active_target": cfg.active_target.as_ref().map(TargetStatus::from),
                    "queue": qstatus,
                    "bundled_server_bin": server_bin,
                    "bundled_web_dist": web_dist,
                });
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&payload)?);
                } else {
                    println!("MemoBaton Desktop ({})", bundle.platform_name);
                    println!("  mode: {:?}", cfg.mode());
                    println!("  daemon_running: {daemon_running}");
                    println!("  local_server_enabled: {}", cfg.local_server_enabled);
                    println!("  recording_enabled: {}", cfg.recording_enabled);
                    println!("  autostart_enabled: {autostart}");
                    println!(
                        "  queue: outstanding={} current / {} total, {} pending ({} bytes), {} failed, retained={} / {} bytes",
                        qstatus.current_outstanding, qstatus.total_outstanding,
                        qstatus.pending, qstatus.pending_bytes, qstatus.failed,
                        qstatus.retained_bytes, qstatus.max_retained_bytes
                    );
                    if qstatus.total_outstanding > qstatus.current_outstanding {
                        println!("  {}", shortcuts::ORIGINAL_PAIRING);
                    }
                    if let Some(t) = &cfg.active_target {
                        println!("  target: {} (instance={})", t.server_url, t.instance_id);
                    } else {
                        println!("  target: <unpaired>");
                    }
                }
            }

            Commands::PairLocal {
                port,
                data_dir,
                json: as_json,
            } => {
                let (profile_lock, mut cfg) = locked_config(&home, port)?;
                let server_bin = locate_server_binary(cli.server_bin.as_deref())
                    .ok_or("memobaton-server binary not found")?;
                let ddir = data_dir.unwrap_or_else(|| cfg.local_data_dir.clone());
                let existing_console = bundle
                    .secrets
                    .get("local:console")?
                    .filter(|s| !s.is_empty());
                let existing_rec = bundle
                    .secrets
                    .get("local:recording")?
                    .filter(|s| !s.is_empty());
                let res = pair_local_cli(
                    &server_bin,
                    &ddir,
                    existing_console.as_deref(),
                    existing_rec.as_deref(),
                )?;
                bundle
                    .secrets
                    .set("local:console", res.console_token.expose())?;
                bundle
                    .secrets
                    .set("local:recording", res.recording_token.expose())?;

                let fp = credential_fingerprint(res.recording_token.expose());
                cfg.local_server_port = port;
                cfg.local_data_dir = ddir;
                cfg.local_server_enabled = true;
                cfg.active_target = Some(TargetBinding {
                    mode: TargetMode::Local,
                    server_url: format!("http://127.0.0.1:{port}"),
                    instance_id: res.instance_id.clone(),
                    credential_fingerprint: fp.clone(),
                    device_name: format!("desktop-{}", bundle.platform_name),
                    recording_secret_ref: "local:recording".to_string(),
                    console_secret_ref: Some("local:console".to_string()),
                    managed_local: true,
                    hub_name: None,
                });
                cfg.save(&config_path(&home))?;
                drop(profile_lock);
                let _ = send_control_command(&home, "/control/reload-target", json!({})).await;

                // Never output raw tokens!
                let out = json!({
                    "ok": res.ready,
                    "mode": "local",
                    "server_url": format!("http://127.0.0.1:{port}"),
                    "instance_id": res.instance_id,
                    "credential_fingerprint": fp,
                });
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    println!("Paired local server (instance={}, fp={fp})", res.instance_id);
                }
            }

            Commands::PairRemote {
                url,
                preview_only,
                device_name,
                json: as_json,
            } => {
                if preview_only {
                    let preview = preview_pairing_link(&url).await?;
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&preview)?);
                    } else {
                        println!(
                            "Preview: instance={}, purpose={}, name={}, scopes={}",
                            preview.instance_id,
                            preview.purpose,
                            preview.name,
                            preview.scopes.join(",")
                        );
                    }
                    return Ok(());
                }

                let shortcuts::PairOutcome::Recorder(res) =
                    shortcuts::pair(&home, bundle.secrets.as_ref(), &url, device_name.as_deref()).await?
                else {
                    return Err("请在浏览器中打开原客户端链接并确认授权，链接尚未兑换".into());
                };
                let fp = &res.credential_fingerprint;
                let _ = send_control_command(&home, "/control/reload-target", json!({})).await;

                let out = json!({
                    "ok": true,
                    "mode": res.mode,
                    "server_url": res.server_url,
                    "instance_id": res.instance_id,
                    "device_name": res.device_name,
                    "credential_fingerprint": fp,
                });
                if as_json {
                    println!("{}", serde_json::to_string_pretty(&out)?);
                } else {
                    println!(
                        "Paired remote target {} (instance={}, fp={fp})",
                        res.server_url, res.instance_id
                    );
                }
            }

            Commands::Record { action } => {
                let cfg = update_config_flag(&home, 8766, |cfg| {
                    cfg.recording_enabled = matches!(action.as_str(), "start" | "resume");
                })?;
                let notified = send_control_command(
                    &home,
                    "/control/record",
                    json!({ "action": action }),
                )
                .await;
                println!(
                    "Recording flag set to {} (local_server_enabled={}, daemon_notified={notified})",
                    cfg.recording_enabled, cfg.local_server_enabled
                );
            }

            Commands::Mode { mode } => {
                let cfg = update_config_flag(&home, 8766, |cfg| {
                    cfg.local_server_enabled = mode == "local";
                    if mode == "remote" {
                        if let Some(remote) = cfg.last_remote.clone() {
                            cfg.active_target = Some(remote);
                        }
                    }
                })?;
                let notified =
                    send_control_command(&home, "/control/mode", json!({ "mode": mode })).await;
                println!(
                    "Mode updated: local_server_enabled={} (recording_enabled={}, daemon_notified={notified})",
                    cfg.local_server_enabled, cfg.recording_enabled
                );
            }

            Commands::OpenWeb { url } => {
                let cfg = load_or_default(&home, 8766);
                let target_url = url
                    .or_else(|| cfg.active_target.as_ref().map(|t| t.server_url.clone()))
                    .unwrap_or_else(|| format!("http://127.0.0.1:{}", cfg.local_server_port));
                platform::open_in_browser(&target_url)?;
                println!("Opened {target_url}");
            }

            Commands::Queue {
                action,
                json: as_json,
            } => {
                let cfg = load_or_default(&home, 8766);
                let mut qcfg = QueueConfig::new(home.join("queue"));
                qcfg.max_bytes = cfg.recording.max_queue_bytes;
                let queue = RecordingQueue::open(qcfg)?;
                if action == "flush" {
                    let target = cfg
                        .active_target
                        .ok_or("no active target paired; run pair-local or pair-remote first")?;
                    let outcome = queue
                        .flush_for_target(&target, bundle.secrets.as_ref(), now_ms())
                        .await?;
                    let st = queue.status_for_target(Some(&target))?;
                    if as_json {
                        let mut response = serde_json::to_value(&outcome)?;
                        response["total_outstanding"] = json!(st.total_outstanding);
                        println!("{}", serde_json::to_string_pretty(&response)?);
                    } else {
                        println!(
                            "Flushed: uploaded={}, failed={}, remaining={} current / {} total, paused={:?}",
                            outcome.uploaded,
                            outcome.failed_archived,
                            outcome.remaining, st.total_outstanding,
                            outcome.paused_reason
                        );
                        if st.total_outstanding > st.current_outstanding {
                            println!("{}", shortcuts::ORIGINAL_PAIRING);
                        }
                    }
                } else {
                    let st = queue.status_for_target(cfg.active_target.as_ref())?;
                    if as_json {
                        println!("{}", serde_json::to_string_pretty(&st)?);
                    } else {
                        println!(
                            "Queue: outstanding={} current / {} total, pending={} ({} bytes / max {}), failed={}, retained={} / {} bytes, paused={:?}",
                            st.current_outstanding, st.total_outstanding,
                            st.pending, st.pending_bytes, st.max_bytes, st.failed, st.retained_bytes, st.max_retained_bytes, st.paused_reason
                        );
                        if st.total_outstanding > st.current_outstanding {
                            println!("{}", shortcuts::ORIGINAL_PAIRING);
                        }
                    }
                }
            }

            Commands::Autostart { action } => {
                match action.as_str() {
                    "enable" => {
                        bundle.autostart.set_enabled(true)?;
                        update_config_flag(&home, 8766, |cfg| cfg.autostart_enabled = true)?;
                        println!("Autostart enabled");
                    }
                    "disable" => {
                        bundle.autostart.set_enabled(false)?;
                        update_config_flag(&home, 8766, |cfg| cfg.autostart_enabled = false)?;
                        println!("Autostart disabled");
                    }
                    _ => {
                        let enabled = bundle.autostart.is_enabled()?;
                        println!("Autostart enabled: {enabled}");
                    }
                }
            }
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use memobaton_desktop_core::audio::DeterministicTestSource;
    use memobaton_desktop_core::platform::{
        InMemoryAutostart, InMemoryDeviceMonitor, InMemoryPermissions, InMemorySecretStore,
        InMemoryTray, MicPermission, SecretStore, TrayMenuState,
    };
    use std::path::Path;
    use tokio::net::TcpListener;

    #[test]
    fn macos_plist_security_permissions_and_tray_helpers() {
        let plist = platform::macos::build_launch_agent_plist(
            "org.memobaton.desktop",
            Path::new("/Applications/MemoBaton.app/Contents/MacOS/memobaton-desktop"),
            &["start", "--label", "A&B<C>"],
        );
        assert!(plist.contains("<string>org.memobaton.desktop</string>"));
        assert!(plist.contains("A&amp;B&lt;C&gt;"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert_eq!(
            platform::macos::escape_security_arg("abc\"def\\ghi"),
            "\"abc\\\"def\\\\ghi\""
        );
        let store = platform::macos::MacOsKeychainStore::new("org.memobaton.test");
        assert!(store.set("acct", "bad\nline").is_err());
        assert!(store.set("acct", "bad\rline").is_err());
        assert!(store.set("acct", "bad\0line").is_err());

        assert_eq!(
            platform::macos::map_av_authorization_status(0),
            MicPermission::NotDetermined
        );
        assert_eq!(
            platform::macos::map_av_authorization_status(1),
            MicPermission::Restricted
        );
        assert_eq!(
            platform::macos::map_av_authorization_status(2),
            MicPermission::Denied
        );
        assert_eq!(
            platform::macos::map_av_authorization_status(3),
            MicPermission::Granted
        );
        assert_eq!(
            platform::macos::map_av_authorization_status(99),
            MicPermission::Unknown
        );

        let state = TrayMenuState {
            local_server_running: true,
            recording_active: true,
            recording_paused: false,
            voice_active: false,
            autostart: false,
            pending_uploads: 3,
            total_uploads: 3,
            paused_reason: None,
            target_summary: "http://127.0.0.1:8766".into(),
            tooltip: "MemoBaton recording".into(),
        };
        let model = platform::build_tray_menu_model_for_lang(&state, platform::UiLang::En);
        assert_eq!(model.status_title, "M●");
        assert_eq!(model.toggle_recording_label, "Stop Recording");
        assert!(model.mode_local_label.contains("Local Server"));
        assert_eq!(model.flush_queue_label, "Flush Queue (3)");
        assert_eq!(model.quit_label, "Quit MemoBaton");

        let model_zh = platform::build_tray_menu_model_for_lang(&state, platform::UiLang::Zh);
        assert_eq!(model_zh.status_title, "M●");
        assert_eq!(model_zh.toggle_recording_label, "停止录音");
        assert_eq!(model_zh.mode_local_label, "✓ 本机服务运行中");
        assert_eq!(model_zh.mode_remote_label, "停止本机服务");
        assert_eq!(model_zh.open_web_label, "打开网页控制台");
        assert_eq!(model_zh.flush_queue_label, "立即上传队列 (3)");
        assert_eq!(model_zh.quit_label, "退出续记");
        assert!(model_zh.tooltip.starts_with("续记"));
        assert!(model_zh.tooltip.contains("运行中"));
        assert!(model_zh.tooltip.contains("录制中"));

        let stranded = TrayMenuState {
            pending_uploads: 0,
            total_uploads: 1,
            ..state.clone()
        };
        let menu = platform::build_tray_menu_model_for_lang(&stranded, platform::UiLang::Zh);
        assert!(menu.summary_line.contains("当前 0 / 全部 1"));
        assert!(!menu.can_flush);
        assert!(menu.shortcuts.iter().any(|(id, _)| *id == 17));
        assert_eq!(
            tray_action_to_command(TrayAction::ManageQueue),
            ControlCommand::ManageQueue
        );

        let paused_state = TrayMenuState {
            local_server_running: false,
            recording_active: false,
            recording_paused: false,
            voice_active: false,
            autostart: false,
            pending_uploads: 1,
            total_uploads: 1,
            paused_reason: Some("InstanceMismatch".into()),
            target_summary: "https://remote.example".into(),
            tooltip: "MemoBaton paused".into(),
        };
        let paused_model =
            platform::build_tray_menu_model_for_lang(&paused_state, platform::UiLang::En);
        assert_eq!(paused_model.status_title, "M!");
        assert!(paused_model
            .summary_line
            .contains("paused: InstanceMismatch"));

        let paused_zh = platform::build_tray_menu_model_for_lang(
            &TrayMenuState {
                target_summary: "unpaired".into(),
                ..paused_state
            },
            platform::UiLang::Zh,
        );
        assert_eq!(paused_zh.status_title, "M!");
        assert!(paused_zh.summary_line.contains("目标：未配对"));
        assert!(paused_zh
            .summary_line
            .contains("（已暂停：InstanceMismatch）"));

        assert_eq!(platform::parse_ui_lang("zh-Hans-CN"), platform::UiLang::Zh);
        assert_eq!(platform::parse_ui_lang("zh_TW.UTF-8"), platform::UiLang::Zh);
        assert_eq!(platform::parse_ui_lang("en-US"), platform::UiLang::En);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_preferred_language_and_reopen_delegate() {
        assert!(platform::macos::preferred_language_tag().is_some());
        assert!(platform::macos::verify_delegate_selectors_for_test());
    }

    #[test]
    fn windows_run_command_cred_consent_and_tray_tip_helpers() {
        let cmd = platform::windows::build_run_command(
            Path::new(r"C:\Program Files\MemoBaton\memobaton-desktop.exe"),
            &["start", "--home", r"C:\My Data\MemoBaton"],
        );
        assert_eq!(
            cmd,
            "\"C:\\Program Files\\MemoBaton\\memobaton-desktop.exe\" start --home \"C:\\My Data\\MemoBaton\""
        );
        assert_eq!(
            platform::windows::credential_target_name("MemoBatonDesktop", "local:recording"),
            "MemoBatonDesktop:local:recording"
        );

        assert_eq!(
            platform::windows::parse_consent_store_value("Allow"),
            MicPermission::Granted
        );
        assert_eq!(
            platform::windows::parse_consent_store_value(" deny "),
            MicPermission::Denied
        );
        assert_eq!(
            platform::windows::parse_consent_store_value("Prompt"),
            MicPermission::Granted
        );
        assert_eq!(
            platform::windows::parse_consent_store_value("unknown-state"),
            MicPermission::Granted
        );

        let tip = platform::windows::encode_notify_tip("MemoBaton | rec:on");
        let decoded: String = tip
            .iter()
            .copied()
            .take_while(|&u| u != 0)
            .collect::<Vec<_>>()
            .pipe_utf16();
        assert_eq!(decoded, "MemoBaton | rec:on");

        // Long string with multi-unit emoji truncates cleanly without splitting surrogate pair
        let long = format!("{}🎙️{}", "a".repeat(126), "z".repeat(10));
        let truncated = platform::windows::encode_notify_tip(&long);
        assert_eq!(truncated[127], 0);
        let len = truncated.iter().position(|&u| u == 0).unwrap();
        assert!(len <= 127);
        assert!(String::from_utf16(&truncated[..len]).is_ok());
    }

    trait PipeUtf16 {
        fn pipe_utf16(self) -> String;
    }

    impl PipeUtf16 for Vec<u16> {
        fn pipe_utf16(self) -> String {
            String::from_utf16_lossy(&self)
        }
    }

    #[tokio::test]
    async fn control_endpoint_enforces_token_hides_secrets_and_dispatches_commands() {
        let tmp = std::env::temp_dir().join(format!(
            "memobaton-control-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let cfg = DesktopConfig::new(tmp.clone(), 18766);
        let queue = Arc::new(RecordingQueue::open(QueueConfig::new(tmp.join("queue"))).unwrap());
        let secrets = Arc::new(InMemorySecretStore::default());
        secrets
            .set("local:recording", "super_secret_token_never_leak")
            .unwrap();
        let ctrl = Arc::new(DesktopController::new(
            cfg,
            queue,
            secrets,
            Arc::new(InMemoryAutostart::default()),
            Arc::new(InMemoryTray::default()),
            Arc::new(InMemoryDeviceMonitor::default()),
            Arc::new(InMemoryPermissions::default()),
            Box::new(DeterministicTestSource::new("test", vec![])),
        ));
        ctrl.set_target(TargetBinding {
            mode: TargetMode::Local,
            server_url: "http://127.0.0.1:18766".into(),
            instance_id: "inst-ctrl-1".into(),
            credential_fingerprint: credential_fingerprint("super_secret_token_never_leak"),
            device_name: "desk-test".into(),
            recording_secret_ref: "local:recording".into(),
            console_secret_ref: None,
            managed_local: true,
            hub_name: None,
        })
        .unwrap();

        let (cmd_tx, mut cmd_rx) = mpsc::channel(8);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        let token = write_control_files(&tmp, &url).unwrap();

        // control.json must NOT contain the control token or recording secret.
        let meta_raw = std::fs::read_to_string(tmp.join(control::CONTROL_META_FILE)).unwrap();
        assert!(!meta_raw.contains(&token));
        assert!(!meta_raw.contains("super_secret_token_never_leak"));

        let router = build_control_router(ControlState {
            controller: ctrl,
            cmd_tx,
            token: token.clone(),
            platform_name: "test",
            headless: true,
            capture_error: Arc::new(Mutex::new(None)),
            active_web_url: Arc::new(Mutex::new("http://127.0.0.1:18766".into())),
            home: tmp.clone(),
            port: 18766,
            secrets: Arc::new(InMemorySecretStore::default()),
            voice_panel: Arc::new(voice::PanelVoiceManager::new()),
            remote_health: Arc::new(Mutex::new(HashMap::new())),
            updater: Arc::new(tokio::sync::Mutex::new(
                memobaton_desktop_core::updater::DesktopUpdaterState::default(),
            )),
        });
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        // Unauthorized request rejected
        let unauth = client
            .get(format!("{url}/control/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Authorized status hides all raw secrets
        let ok_status = client
            .get(format!("{url}/control/status"))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_status.status(), StatusCode::OK);
        let body = ok_status.text().await.unwrap();
        assert!(body.contains("inst-ctrl-1"));
        assert!(!body.contains("super_secret_token_never_leak"));
        assert!(!body.contains(&token));

        // Command dispatch via helper
        assert!(send_control_command(&tmp, "/control/record", json!({ "action": "toggle" })).await);
        assert_eq!(cmd_rx.recv().await, Some(ControlCommand::RecordToggle));

        assert!(send_control_command(&tmp, "/control/mode", json!({ "mode": "remote" })).await);
        assert_eq!(cmd_rx.recv().await, Some(ControlCommand::ModeRemote));

        assert!(send_control_command(&tmp, "/control/reload-target", json!({})).await);
        assert_eq!(cmd_rx.recv().await, Some(ControlCommand::ReloadTarget));

        assert!(send_control_command(&tmp, "/control/quit", json!({})).await);
        assert_eq!(cmd_rx.recv().await, Some(ControlCommand::Quit));

        // Strict loopback control URL validation rejects userinfo bypasses
        assert!(control::is_strict_loopback_control_url(
            "http://127.0.0.1:18766"
        ));
        assert!(!control::is_strict_loopback_control_url(
            "http://127.0.0.1:8766@evil.example"
        ));
        assert!(!control::is_strict_loopback_control_url(
            "https://127.0.0.1:18766"
        ));
        assert!(!control::is_strict_loopback_control_url(
            "http://localhost:18766"
        ));

        remove_control_files(&tmp);
        assert!(!tmp.join(control::CONTROL_META_FILE).exists());
        assert!(!tmp.join(control::CONTROL_TOKEN_FILE).exists());
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn startup_reloads_repaired_binding_after_pair_local_publishes() {
        let home = std::env::temp_dir().join(format!(
            "memobaton-pair-race-{}",
            memobaton_desktop_core::generate_recording_id()
        ));
        let secrets = InMemorySecretStore::default();
        secrets.set("local:console", "console").unwrap();
        secrets.set("local:recording", "before-restore").unwrap();
        let mut initial = DesktopConfig::new(home.clone(), 8766);
        initial.active_target = Some(TargetBinding {
            mode: TargetMode::Local,
            server_url: "http://127.0.0.1:8766".into(),
            instance_id: "restored".into(),
            credential_fingerprint: credential_fingerprint("before-restore"),
            device_name: "desktop".into(),
            recording_secret_ref: "local:recording".into(),
            console_secret_ref: Some("local:console".into()),
            managed_local: true,
            hub_name: None,
        });
        initial.save(&config_path(&home)).unwrap();
        // Start has read its snapshot, then pair-local updates the secret while
        // the local server starts. The old fingerprint must not survive restart.
        let stale = read_config(&home, 8766).unwrap();
        let (writer, mut paired) = locked_config(&home, 8766).unwrap();
        secrets.set("local:recording", "after-restore").unwrap();
        assert!(local_target_needs_pairing(&stale, &secrets));
        let contender = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(home.join("desktop.lock"))
            .unwrap();
        assert!(matches!(
            contender.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(contender);
        std::thread::scope(|threads| {
            let startup = threads.spawn(|| {
                let (_guard, mut cfg) = locked_config(&home, 8766).unwrap();
                assert!(!local_target_needs_pairing(&cfg, &secrets));
                auto_pair_local_if_needed(&mut cfg, &secrets, None, "test", 8766);
                cfg.save(&config_path(&home)).unwrap();
            });
            paired
                .active_target
                .as_mut()
                .unwrap()
                .credential_fingerprint = credential_fingerprint("after-restore");
            paired.save(&config_path(&home)).unwrap();
            drop(writer);
            startup.join().unwrap();
        });
        let restarted = read_config(&home, 8766).unwrap();
        assert_eq!(restarted.active_target, paired.active_target);
        assert!(!local_target_needs_pairing(&restarted, &secrets));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn startup_preserves_remote_active_target_when_local_server_enabled() {
        let tmp = std::env::temp_dir().join(format!(
            "memobaton-keep-remote-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let secrets = InMemorySecretStore::default();
        secrets.set("remote:abc:recording", "remote-token").unwrap();

        let remote = TargetBinding {
            mode: TargetMode::Remote,
            server_url: "https://hub.example.ts.net".into(),
            instance_id: "inst-remote-1".into(),
            credential_fingerprint: credential_fingerprint("remote-token"),
            device_name: "mac-desktop".into(),
            recording_secret_ref: "remote:abc:recording".into(),
            console_secret_ref: None,
            managed_local: false,
            hub_name: Some("Office Hub".into()),
        };
        let mut cfg = DesktopConfig::new(tmp.clone(), 8766);
        cfg.local_server_enabled = true;
        cfg.active_target = Some(remote.clone());
        cfg.upsert_saved_remote(remote.clone());
        cfg.save(&config_path(&tmp)).unwrap();

        let loaded = read_config(&tmp, 8766).unwrap();
        let active_is_remote = loaded.active_target.as_ref().is_some_and(|t| {
            t.mode == TargetMode::Remote && !t.managed_local && t.credential_is_paired()
        });
        assert!(active_is_remote);
        if loaded.local_server_enabled && !active_is_remote {
            panic!("should not overwrite paired remote target during startup");
        }
        assert_eq!(loaded.active_target.as_ref(), Some(&remote));
        assert_eq!(loaded.all_saved_remotes(), vec![remote]);

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn updating_config_flag_preserves_newly_paired_active_target() {
        let tmp = std::env::temp_dir().join(format!(
            "memobaton-cfg-reload-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        // Simulate daemon starting unpaired.
        let initial = DesktopConfig::new(tmp.clone(), 8766);
        initial.save(&config_path(&tmp)).unwrap();
        let queue = Arc::new(RecordingQueue::open(QueueConfig::new(tmp.join("queue"))).unwrap());
        let ctrl = DesktopController::new(
            initial,
            queue,
            Arc::new(InMemorySecretStore::default()),
            Arc::new(InMemoryAutostart::default()),
            Arc::new(InMemoryTray::default()),
            Arc::new(InMemoryDeviceMonitor::default()),
            Arc::new(InMemoryPermissions::default()),
            Box::new(DeterministicTestSource::new("test", vec![])),
        );
        assert!(ctrl.active_target().is_none());

        // Simulate external pair-local / pair-remote writing active_target while daemon runs.
        let mut paired = load_or_default(&tmp, 8766);
        paired.active_target = Some(TargetBinding {
            mode: TargetMode::Remote,
            server_url: "https://mem.example.com".into(),
            instance_id: "inst-live-pair-1".into(),
            credential_fingerprint: credential_fingerprint("tok-xyz"),
            device_name: "mac-desktop".into(),
            recording_secret_ref: "remote:inst-live-pair-1:recording".into(),
            console_secret_ref: None,
            managed_local: false,
            hub_name: None,
        });
        paired.save(&config_path(&tmp)).unwrap();

        // Toggle recording_enabled and local_server_enabled via update_config_flag.
        update_config_flag(&tmp, 8766, |c| c.recording_enabled = true).unwrap();
        update_config_flag(&tmp, 8766, |c| c.local_server_enabled = false).unwrap();

        let reloaded = load_or_default(&tmp, 8766);
        assert!(reloaded.recording_enabled);
        assert!(!reloaded.local_server_enabled);
        assert_eq!(
            reloaded
                .active_target
                .as_ref()
                .map(|t| t.instance_id.as_str()),
            Some("inst-live-pair-1")
        );

        // sync_target_from_disk loads the newly paired target into DesktopController.
        let synced = sync_target_from_disk(&tmp, 8766, &ctrl).unwrap();
        assert_eq!(synced.instance_id, "inst-live-pair-1");
        assert_eq!(
            ctrl.active_target()
                .as_ref()
                .map(|t| t.instance_id.as_str()),
            Some("inst-live-pair-1")
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn web_host_serves_static_spa_and_blocks_traversal() {
        let tmp = std::env::temp_dir().join(format!(
            "memobaton-web-host-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("index.html"), "<html>ok</html>").unwrap();
        std::fs::write(tmp.join("app.js"), "console.log(1);").unwrap();

        let router = web_host::build_web_host_router(tmp.clone(), "http://127.0.0.1:1".into());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = reqwest::Client::new();
        let index = client.get(format!("http://{addr}/")).send().await.unwrap();
        assert_eq!(index.status(), StatusCode::OK);
        assert!(index.text().await.unwrap().contains("ok"));

        let js = client
            .get(format!("http://{addr}/app.js"))
            .send()
            .await
            .unwrap();
        assert_eq!(js.status(), StatusCode::OK);
        assert!(js
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("javascript"));

        // SPA fallback
        let spa = client
            .get(format!("http://{addr}/projects/alpha"))
            .send()
            .await
            .unwrap();
        assert_eq!(spa.status(), StatusCode::OK);
        assert!(spa.text().await.unwrap().contains("ok"));

        // Path traversal blocked on the wire (raw HTTP avoids reqwest normalizing `..`)
        for raw_path in ["/%2e%2e/etc/passwd", "/../etc/passwd"] {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            let req =
                format!("GET {raw_path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
            stream.write_all(req.as_bytes()).await.unwrap();
            let mut buf = String::new();
            stream.read_to_string(&mut buf).await.unwrap();
            assert!(
                buf.starts_with("HTTP/1.1 400") || buf.starts_with("HTTP/1.1 404"),
                "expected 400/404 for {raw_path}, got: {}",
                buf.lines().next().unwrap_or("")
            );
        }

        let missing = client
            .get(format!("http://{addr}/missing.js"))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn cli_defaults_to_start_with_no_args_and_strips_psn() {
        let filtered = filter_launch_args(["memobaton-desktop", "-psn_0_123456"]);
        assert_eq!(filtered, vec![OsString::from("memobaton-desktop")]);

        let cli = Cli::try_parse_from(filtered).unwrap();
        assert!(cli.command.is_none());
        let cmd = cli
            .command
            .unwrap_or_else(|| Commands::Start(default_start_args_for_launch(true)));
        match cmd {
            Commands::Start(args) => {
                assert_eq!(args.port, 8766);
                assert!(!args.no_local_server);
                assert!(!args.headless);
                assert!(!args.open_browser);
            }
            other => panic!("expected default Start command, got {other:?}"),
        }

        assert!(!default_start_args_for_launch(true).open_browser);
        assert!(!default_start_args_for_launch(false).open_browser);

        let cli_explicit = Cli::try_parse_from(["memobaton-desktop", "start"]).unwrap();
        match cli_explicit.command {
            Some(Commands::Start(args)) => assert!(!args.open_browser),
            other => panic!("expected explicit Start command, got {other:?}"),
        }

        let filtered_with_sub =
            filter_launch_args(["memobaton-desktop", "-psn_0_99", "status", "--json"]);
        let cli_sub = Cli::try_parse_from(filtered_with_sub).unwrap();
        assert!(matches!(
            cli_sub.command,
            Some(Commands::Status { json: true })
        ));
    }

    #[tokio::test]
    async fn build_console_open_url_uses_one_time_ticket_and_falls_back() {
        use axum::{http::HeaderMap, routing::post, Router};

        let secrets = InMemorySecretStore::default();
        assert_eq!(
            build_console_open_url("https://remote.example", None, &secrets, false).await,
            "https://remote.example"
        );
        assert_eq!(
            build_console_open_url("http://127.0.0.1:8766", None, &secrets, true).await,
            "http://127.0.0.1:8766"
        );

        secrets.set("local:console", "console_tok_123").unwrap();
        let app = Router::new().route(
            "/api/admin/console-launch-ticket",
            post(|headers: HeaderMap| async move {
                let auth_ok = headers.get("authorization").and_then(|v| v.to_str().ok())
                    == Some("Bearer console_tok_123");
                let admin_ok = headers
                    .get("x-memobaton-admin")
                    .and_then(|v| v.to_str().ok())
                    == Some("1");
                if auth_ok && admin_ok {
                    (
                        StatusCode::OK,
                        axum::Json(json!({ "ticket": "tkt_once_1" })),
                    )
                } else {
                    (StatusCode::UNAUTHORIZED, axum::Json(json!({})))
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        assert_eq!(
            build_console_open_url(&base, None, &secrets, true).await,
            format!("{base}/#launch=tkt_once_1")
        );
        assert_eq!(build_console_open_url(&base, None, &secrets, false).await, base);

        secrets.set("local:console", "wrong_token").unwrap();
        assert_eq!(build_console_open_url(&base, None, &secrets, true).await, base);
    }

    #[test]
    fn invalid_config_is_never_replaced_with_defaults() {
        let home = std::env::temp_dir().join(memobaton_desktop_core::generate_recording_id());
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(config_path(&home), "{").unwrap();
        assert!(update_config_flag(&home, 8766, |c| c.local_server_enabled = true).is_err());
        assert_eq!(std::fs::read_to_string(config_path(&home)).unwrap(), "{");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn failed_recording_does_not_persist_recording_enabled() {
        let tmp = std::env::temp_dir().join(format!(
            "memobaton-rec-fail-persist-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&tmp).unwrap();

        let cfg = DesktopConfig::new(tmp.clone(), 18766);
        cfg.save(&config_path(&tmp)).unwrap();
        let queue = Arc::new(RecordingQueue::open(QueueConfig::new(tmp.join("queue"))).unwrap());
        let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::default());
        let ctrl = DesktopController::new(
            cfg,
            queue,
            Arc::clone(&secrets),
            Arc::new(InMemoryAutostart::default()),
            Arc::new(InMemoryTray::default()),
            Arc::new(InMemoryDeviceMonitor::default()),
            Arc::new(InMemoryPermissions::with_status(MicPermission::Denied)),
            Box::new(DeterministicTestSource::new("test", vec![])),
        );
        let capture_error = Arc::new(Mutex::new(None));

        let started = handle_record_start_command(&tmp, 18766, &ctrl, &capture_error, &secrets);
        assert!(!started);
        assert!(capture_error.lock().unwrap().is_some());
        let saved = load_or_default(&tmp, 18766);
        assert!(
            !saved.recording_enabled,
            "failed recording must not persist recording_enabled = true"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn web_host_rewrites_origin_rejects_csrf_proxies_oauth_and_large_body() {
        use axum::{
            body::Bytes,
            http::HeaderMap,
            routing::{get, post},
            Router,
        };

        let tmp = std::env::temp_dir().join(format!(
            "memobaton-web-host-proxy-test-{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("index.html"), "<html>ok</html>").unwrap();

        let seen_origin = Arc::new(Mutex::new(None::<String>));
        let seen_len = Arc::new(Mutex::new(0usize));
        let upstream = Router::new()
            .route(
                "/api/echo-origin",
                post({
                    let seen_origin = seen_origin.clone();
                    let seen_len = seen_len.clone();
                    move |headers: HeaderMap, body: Bytes| {
                        let seen_origin = seen_origin.clone();
                        let seen_len = seen_len.clone();
                        async move {
                            *seen_origin.lock().unwrap() = headers
                                .get("origin")
                                .and_then(|v| v.to_str().ok())
                                .map(ToString::to_string);
                            *seen_len.lock().unwrap() = body.len();
                            StatusCode::OK
                        }
                    }
                }),
            )
            .route(
                "/oauth/authorize",
                get(|| async { (StatusCode::OK, "oauth-ok") }),
            )
            .route(
                "/.well-known/oauth-authorization-server",
                get(|| async { (StatusCode::OK, "well-known-ok") }),
            )
            .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024));
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let upstream_origin = format!("http://{upstream_addr}");
        tokio::spawn(async move {
            let _ = axum::serve(upstream_listener, upstream).await;
        });

        let router = web_host::build_web_host_router(tmp.clone(), upstream_origin.clone());
        let host_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host_addr = host_listener.local_addr().unwrap();
        let host_origin = format!("http://{host_addr}");
        tokio::spawn(async move {
            let _ = axum::serve(host_listener, router).await;
        });

        let client = reqwest::Client::new();

        // 1. Cross-origin CSRF from arbitrary tab is rejected with 403 origin_denied
        let csrf = client
            .post(format!("{host_origin}/api/echo-origin"))
            .header("origin", "http://evil.example")
            .body("hi")
            .send()
            .await
            .unwrap();
        assert_eq!(csrf.status(), StatusCode::FORBIDDEN);
        assert!(csrf.text().await.unwrap().contains("origin_denied"));

        // 2. Different loopback port Origin is also rejected
        let other_port = client
            .post(format!("{host_origin}/api/echo-origin"))
            .header("origin", "http://127.0.0.1:1")
            .body("hi")
            .send()
            .await
            .unwrap();
        assert_eq!(other_port.status(), StatusCode::FORBIDDEN);

        // 3. Same loopback Origin passes AND is rewritten to upstream origin, with >4 MiB body!
        let payload = vec![b'x'; 5 * 1024 * 1024];
        let ok = client
            .post(format!("{host_origin}/api/echo-origin"))
            .header("origin", &host_origin)
            .body(payload)
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(
            seen_origin.lock().unwrap().as_deref(),
            Some(upstream_origin.as_str())
        );
        assert_eq!(*seen_len.lock().unwrap(), 5 * 1024 * 1024);

        // 4. /oauth/* and /.well-known/* are proxied
        assert!(web_host::is_proxied_path("/oauth/authorize"));
        assert!(web_host::is_proxied_path(
            "/.well-known/oauth-authorization-server"
        ));
        let oauth = client
            .get(format!("{host_origin}/oauth/authorize"))
            .send()
            .await
            .unwrap();
        assert_eq!(oauth.status(), StatusCode::OK);
        assert_eq!(oauth.text().await.unwrap(), "oauth-ok");

        let wk = client
            .get(format!(
                "{host_origin}/.well-known/oauth-authorization-server"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(wk.status(), StatusCode::OK);
        assert_eq!(wk.text().await.unwrap(), "well-known-ok");

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[tokio::test]
    async fn notify_backend_recording_prepare_sends_recording_auth_without_admin_and_ignores_offline(
    ) {
        use axum::{http::HeaderMap, routing::post, Router};

        let captured = Arc::new(Mutex::new(None::<(Option<String>, Option<String>, bool)>));
        let app = Router::new()
            .route(
                "/api/instance",
                axum::routing::get(|| async {
                    (StatusCode::OK, axum::Json(json!({ "instance_id": "inst-prepare-1" })))
                }),
            )
            .route(
                "/api/recordings/prepare",
                post({
                let captured = Arc::clone(&captured);
                move |headers: HeaderMap| {
                    let captured = Arc::clone(&captured);
                    async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .map(ToString::to_string);
                        let inst = headers
                            .get("x-memobaton-instance-id")
                            .and_then(|v| v.to_str().ok())
                            .map(ToString::to_string);
                        let has_admin = headers.contains_key("x-memobaton-admin");
                        *captured.lock().unwrap() = Some((auth, inst, has_admin));
                        (
                            StatusCode::OK,
                            axum::Json(json!({ "ok": true, "preparing": true })),
                        )
                    }
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let secrets: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::default());
        secrets
            .set("local:recording", "rec_tok_prepare_123")
            .unwrap();
        let target = TargetBinding {
            mode: TargetMode::Local,
            server_url: format!("http://{addr}"),
            instance_id: "inst-prepare-1".into(),
            credential_fingerprint: credential_fingerprint("rec_tok_prepare_123"),
            device_name: "desk-test".into(),
            recording_secret_ref: "local:recording".into(),
            console_secret_ref: Some("local:console".into()),
            managed_local: true,
            hub_name: None,
        };

        notify_backend_recording_prepare(target.clone(), Arc::clone(&secrets)).await;
        assert_eq!(
            *captured.lock().unwrap(),
            Some((
                Some("Bearer rec_tok_prepare_123".to_string()),
                Some("inst-prepare-1".to_string()),
                false
            ))
        );

        // Unreachable endpoint must return silently without panicking or hanging.
        let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);
        let offline_target = TargetBinding {
            server_url: format!("http://{closed_addr}"),
            ..target
        };
        notify_backend_recording_prepare(offline_target, secrets).await;
    }
}
