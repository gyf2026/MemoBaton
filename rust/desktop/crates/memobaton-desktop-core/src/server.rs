//! Managed `memobaton-server` process locator, `--web-dir` capability detector, and lifecycle manager.

use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use thiserror::Error;

pub const MAX_SERVER_LOG_BYTES: u64 = 5 * 1024 * 1024; // 5 MiB

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("memobaton-server binary not found")]
    BinaryNotFound,
    #[error("failed to start memobaton-server: {0}")]
    SpawnFailed(String),
    #[error("memobaton-server exited prematurely: {0}")]
    ExitedEarly(String),
    #[error("memobaton-server did not become ready within timeout")]
    ReadyTimeout,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct LocalServerConfig {
    pub binary_path: PathBuf,
    pub data_dir: PathBuf,
    pub host: String,
    pub port: u16,
    pub require_token: bool,
    pub web_dir: Option<PathBuf>,
    pub desktop_control_url: Option<String>,
    pub desktop_control_token_file: Option<PathBuf>,
}

impl LocalServerConfig {
    pub fn url(&self) -> String {
        let host = if self.host == "0.0.0.0" {
            "127.0.0.1"
        } else {
            self.host.as_str()
        };
        format!("http://{host}:{}", self.port)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalServerStatus {
    pub running: bool,
    pub pid: Option<u32>,
    pub url: Option<String>,
    pub instance_id: Option<String>,
    pub native_web_dir_supported: bool,
    pub web_dir: Option<String>,
}

pub struct LocalServerManager {
    child: Mutex<Option<ManagedChild>>,
}

struct ManagedChild {
    process: Child,
    cfg: LocalServerConfig,
    instance_id: String,
    native_web_dir_supported: bool,
}

impl Default for LocalServerManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalServerManager {
    pub fn new() -> Self {
        Self {
            child: Mutex::new(None),
        }
    }

    pub fn supports_web_dir(binary_path: &Path) -> bool {
        server_command(binary_path)
            .arg("--help")
            .output()
            .map(|out| {
                let text = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                text.contains("--web-dir")
            })
            .unwrap_or(false)
    }

    pub async fn start(&self, cfg: LocalServerConfig) -> Result<LocalServerStatus, ServerError> {
        // Stop any existing managed process first.
        self.stop()?;

        std::fs::create_dir_all(&cfg.data_dir)?;
        let supports_web_dir = cfg.web_dir.is_some() && Self::supports_web_dir(&cfg.binary_path);

        let mut cmd = server_command(&cfg.binary_path);
        cmd.arg("--data-dir")
            .arg(&cfg.data_dir)
            .arg("--host")
            .arg(&cfg.host)
            .arg("--port")
            .arg(cfg.port.to_string());
        if cfg.require_token {
            cmd.arg("--require-token");
        }
        if supports_web_dir {
            if let Some(web_dir) = &cfg.web_dir {
                cmd.arg("--web-dir").arg(web_dir);
            }
        }
        if let Some(url) = &cfg.desktop_control_url {
            cmd.env("MEMOBATON_DESKTOP_CONTROL_URL", url);
        }
        if let Some(tok_file) = &cfg.desktop_control_token_file {
            cmd.env("MEMOBATON_DESKTOP_CONTROL_TOKEN_FILE", tok_file);
        }
        cmd.stdin(Stdio::null());
        let log_path = default_server_log_path(&cfg.data_dir);
        let log_file = open_server_log_file(&log_path, MAX_SERVER_LOG_BYTES)?;
        let stderr_file = log_file.try_clone()?;
        cmd.stdout(Stdio::from(log_file))
            .stderr(Stdio::from(stderr_file));

        let mut process = cmd
            .spawn()
            .map_err(|e| ServerError::SpawnFailed(e.to_string()))?;

        let url = cfg.url();
        let instance_id = match wait_for_instance(&mut process, &url, Duration::from_secs(15)).await
        {
            Ok(id) => id,
            Err(err) => {
                let _ = process.kill();
                let _ = process.wait();
                return Err(err);
            }
        };

        let pid = process.id();
        let web_dir_str = cfg.web_dir.as_ref().map(|p| p.display().to_string());
        *self.child.lock().unwrap() = Some(ManagedChild {
            process,
            cfg,
            instance_id: instance_id.clone(),
            native_web_dir_supported: supports_web_dir,
        });

        Ok(LocalServerStatus {
            running: true,
            pid: Some(pid),
            url: Some(url),
            instance_id: Some(instance_id),
            native_web_dir_supported: supports_web_dir,
            web_dir: web_dir_str,
        })
    }

    pub fn stop(&self) -> Result<(), ServerError> {
        let maybe_child = self.child.lock().unwrap().take();
        if let Some(mut managed) = maybe_child {
            terminate_child(&mut managed.process);
        }
        Ok(())
    }

    pub fn status(&self) -> LocalServerStatus {
        let mut guard = self.child.lock().unwrap();
        if let Some(managed) = guard.as_mut() {
            match managed.process.try_wait() {
                Ok(None) => {
                    return LocalServerStatus {
                        running: true,
                        pid: Some(managed.process.id()),
                        url: Some(managed.cfg.url()),
                        instance_id: Some(managed.instance_id.clone()),
                        native_web_dir_supported: managed.native_web_dir_supported,
                        web_dir: managed.cfg.web_dir.as_ref().map(|p| p.display().to_string()),
                    };
                }
                _ => {
                    *guard = None;
                }
            }
        }
        LocalServerStatus {
            running: false,
            pid: None,
            url: None,
            instance_id: None,
            native_web_dir_supported: false,
            web_dir: None,
        }
    }
}

impl Drop for LocalServerManager {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

async fn wait_for_instance(
    child: &mut Child,
    base_url: &str,
    timeout: Duration,
) -> Result<String, ServerError> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
        .map_err(|e| ServerError::SpawnFailed(e.to_string()))?;
    let probe = format!("{base_url}/api/instance");
    let deadline = Instant::now() + timeout;

    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(ServerError::ExitedEarly(status.to_string()));
        }
        if let Ok(resp) = client.get(&probe).send().await {
            if resp.status().is_success() {
                if let Ok(json) = resp.json::<serde_json::Value>().await {
                    if let Some(id) = json.get("instance_id").and_then(|v| v.as_str()) {
                        if !id.is_empty() {
                            return Ok(id.to_string());
                        }
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    Err(ServerError::ReadyTimeout)
}

fn terminate_child(child: &mut Child) {
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &child.id().to_string()])
            .status();
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Resolve the default log file path for a managed local server (`<home>/logs/memobaton-server.log`).
pub fn default_server_log_path(data_dir: &Path) -> PathBuf {
    let base = if data_dir.file_name().and_then(|n| n.to_str()) == Some("server-data") {
        data_dir.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(data_dir)
    } else {
        data_dir
    };
    base.join("logs").join("memobaton-server.log")
}

/// Open the server log file for append, rotating/truncating if it exceeds `max_bytes`.
pub fn open_server_log_file(path: &Path, max_bytes: u64) -> std::io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let oversized = fs::metadata(path)
        .map(|m| m.len() > max_bytes)
        .unwrap_or(false);
    if oversized {
        let rotated = path.with_extension("log.1");
        let _ = fs::remove_file(&rotated);
        if fs::rename(path, &rotated).is_err() {
            return OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path);
        }
    }
    OpenOptions::new().create(true).append(true).open(path)
}

fn env_var_with_fallback(primary: &str, legacy: &str) -> Option<String> {
    std::env::var(primary)
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var(legacy).ok().filter(|v| !v.is_empty()))
}

fn locate_named_binary(bin_name: &str) -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidates = [
                dir.join(bin_name),
                dir.join("server").join(bin_name),
                dir.join("../Resources").join(bin_name),
                dir.join("../Resources/server").join(bin_name),
            ];
            for c in candidates {
                if c.is_file() {
                    return Some(c);
                }
            }
        }
    }
    // Check workspace build directories for local dev/tests.
    for rel in [
        "target/release",
        "target/debug",
        "../target/release",
        "../target/debug",
        "../../target/release",
        "../../target/debug",
    ] {
        let c = Path::new(rel).join(bin_name);
        if c.is_file() {
            return Some(c);
        }
    }
    None
}

/// Locate bundled or installed `memobaton-server` binary (with fallback to `memophin-server`).
pub fn locate_server_binary(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Some(p.to_path_buf());
        }
    }
    if let Some(env_path) = env_var_with_fallback("MEMOBATON_SERVER_BIN", "MEMOPHIN_SERVER_BIN") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }
    let primary_name = if cfg!(windows) {
        "memobaton-server.exe"
    } else {
        "memobaton-server"
    };
    let legacy_name = if cfg!(windows) {
        "memophin-server.exe"
    } else {
        "memophin-server"
    };
    locate_named_binary(primary_name).or_else(|| locate_named_binary(legacy_name))
}

/// Locate bundled official `frontend/web/dist` (`web-dist/`) directory.
pub fn locate_web_dist(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        if p.join("index.html").is_file() {
            return Some(p.to_path_buf());
        }
    }
    if let Some(env_path) = env_var_with_fallback("MEMOBATON_WEB_DIR", "MEMOPHIN_WEB_DIR") {
        let p = PathBuf::from(env_path);
        if p.join("index.html").is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for c in [
                dir.join("web-dist"),
                dir.join("../Resources/web-dist"),
                dir.join("../Resources/web"),
            ] {
                if c.join("index.html").is_file() {
                    return Some(c);
                }
            }
        }
    }
    for rel in [
        "frontend/web/dist",
        "../../frontend/web/dist",
        "../../../frontend/web/dist",
    ] {
        let c = PathBuf::from(rel);
        if c.join("index.html").is_file() {
            return Some(c);
        }
    }
    None
}

/// Do not pop a console window for probes, pairing, or the managed server.
pub(crate) fn server_command(path: &Path) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new(path);
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        command
    }
    #[cfg(not(windows))]
    Command::new(path)
}
