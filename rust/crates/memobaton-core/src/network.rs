//! Network status, advertised URL persistence, and guarded Tailscale Funnel control.
//!
//! Public exposure via Tailscale Funnel strictly requires explicit
//! `public_access_consent: true`; private tailnet login NEVER implies public consent.

use crate::store::{Store, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::net::{IpAddr, UdpSocket};
use std::process::Command;

pub const KV_ADVERTISED_URLS: &str = "network.advertised_urls.v1";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TailscaleStatus {
    pub cli_installed: bool,
    pub logged_in: bool,
    pub backend_state: String,
    pub tailnet_dns_name: Option<String>,
    pub tailnet_ips: Vec<String>,
    pub funnel_enabled: bool,
    pub funnel_urls: Vec<String>,
    #[serde(default)]
    pub serve_urls: Vec<String>,
    pub guidance: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkStatusReport {
    pub bind_host: String,
    pub bind_port: u16,
    pub lan_ipv4s: Vec<String>,
    pub advertised_urls: Vec<String>,
    pub require_token: bool,
    pub tailscale: TailscaleStatus,
}

/// Only MemoBaton service endpoints. This does not enable listeners or
/// change model, download, OAuth or local console ticket policies.
pub fn backend_url(raw: &str) -> Option<reqwest::Url> {
    let (_, rest) = raw.trim().split_once("://")?;
    if rest.starts_with('/') || raw.contains(['\\', '?', '#']) || raw.chars().any(char::is_control)
    {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    let host = url.host_str()?;
    if !url.username().is_empty() || url.password().is_some() || url.port() == Some(0) {
        return None;
    }
    if url.scheme() == "https" {
        return Some(url);
    }
    if url.scheme() != "http" {
        return None;
    }
    // Trust numeric private addresses only, never a DNS lookup or suffix.
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    let private = match ip {
        Ok(IpAddr::V4(v4)) => v4.is_private(),
        Ok(IpAddr::V6(v6)) => v6.segments()[0] & 0xfe00 == 0xfc00,
        Err(_) => false,
    };
    (private || crate::llm::is_loopback_host(host)).then_some(url)
}

pub fn load_advertised_urls(store: &Store, fallback: &[String]) -> Vec<String> {
    if let Ok(Some(raw)) = store.get_kv(KV_ADVERTISED_URLS) {
        if let Ok(urls) = serde_json::from_str::<Vec<String>>(&raw) {
            let cleaned: Vec<String> = urls
                .into_iter()
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| backend_url(s).is_some())
                .collect();
            if !cleaned.is_empty() {
                return cleaned;
            }
        }
    }
    fallback
        .iter()
        .filter(|s| backend_url(s).is_some())
        .cloned()
        .collect()
}

pub fn save_advertised_urls(store: &Store, urls: Vec<String>) -> Result<Vec<String>, StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    let mut cleaned = Vec::new();
    for raw in urls {
        let u = raw.trim().trim_end_matches('/').to_string();
        if u.is_empty() {
            continue;
        }
        if backend_url(&u).is_none() {
            return Err(StoreError::Io(
                "需要 HTTPS 或可信局域网 IP 的 HTTP 地址，不能含凭据、参数或片段".into(),
            ));
        }
        if !cleaned.contains(&u) {
            cleaned.push(u);
        }
    }
    if cleaned.len() > 16 {
        return Err(StoreError::Io("too many advertised URLs (max 16)".into()));
    }
    let json = serde_json::to_string(&cleaned).map_err(|e| StoreError::Sqlite(e.to_string()))?;
    store.set_kv(KV_ADVERTISED_URLS, &json)?;
    Ok(cleaned)
}

/// Extract hostnames (lowercased) from configured advertised URLs for Host boundary checks.
pub fn advertised_hostnames(urls: &[String]) -> Vec<String> {
    urls.iter()
        .filter_map(|raw| reqwest::Url::parse(raw.trim()).ok())
        .filter_map(|u| {
            u.host_str().map(|h| {
                h.trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_ascii_lowercase()
            })
        })
        .collect()
}

/// Best-effort detection of host LAN IPv4 addresses without sending packets.
pub fn detect_lan_ipv4s() -> Vec<String> {
    let mut ips = Vec::new();
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        // connect() on UDP does not emit traffic; it selects the outbound interface.
        if sock.connect("192.0.2.1:80").is_ok() {
            if let Ok(local) = sock.local_addr() {
                if let IpAddr::V4(v4) = local.ip() {
                    if !v4.is_loopback() && !v4.is_unspecified() {
                        ips.push(v4.to_string());
                    }
                }
            }
        }
    }
    ips
}

fn find_tailscale_bin() -> Option<String> {
    let candidates = [
        "tailscale",
        "/usr/local/bin/tailscale",
        "/opt/homebrew/bin/tailscale",
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
    ];
    for c in candidates {
        if c.starts_with('/') {
            if std::path::Path::new(c).is_file() {
                return Some(c.to_string());
            }
        } else if Command::new(c).arg("version").output().is_ok() {
            return Some(c.to_string());
        }
    }
    None
}

fn parse_host_tsnet(mode: &str, raw_url: &str) -> Option<TailscaleStatus> {
    let mode_norm = mode.trim().to_ascii_lowercase();
    if !matches!(mode_norm.as_str(), "funnel" | "serve") {
        return None;
    }
    let url = backend_url(raw_url)?;
    if url.scheme() != "https" {
        return None;
    }
    let dns_name = url.host_str().map(str::to_string);
    let origin = url.origin().ascii_serialization();
    let is_funnel = mode_norm == "funnel";
    let guidance = if is_funnel {
        "当前由宿主设备内置 Tailscale（tsnet）托管 Funnel 公网访问。如需开关请在宿主设备本机操作。"
    } else {
        "当前由宿主设备内置 Tailscale（tsnet）托管私网 Serve 访问。如需开关请在宿主设备本机操作。"
    };
    Some(TailscaleStatus {
        cli_installed: false,
        logged_in: true,
        backend_state: "Running".to_string(),
        tailnet_dns_name: dns_name,
        tailnet_ips: Vec::new(),
        funnel_enabled: is_funnel,
        funnel_urls: if is_funnel { vec![origin.clone()] } else { Vec::new() },
        serve_urls: if is_funnel { Vec::new() } else { vec![origin] },
        guidance: guidance.to_string(),
    })
}

/// Embedded host-managed Tailscale (`tsnet`) status injected via environment variables.
pub fn host_tsnet_status() -> Option<TailscaleStatus> {
    let mode = std::env::var("MEMOBATON_TSNET_MODE").ok()?;
    let url = std::env::var("MEMOBATON_TSNET_URL").ok()?;
    parse_host_tsnet(&mode, &url)
}

/// Read-only probe of local `tailscale` CLI status (or host-injected `tsnet` status).
/// Never modifies network state.
pub fn probe_tailscale_status() -> TailscaleStatus {
    if let Some(status) = host_tsnet_status() {
        return status;
    }
    let Some(bin) = find_tailscale_bin() else {
        return TailscaleStatus {
            cli_installed: false,
            logged_in: false,
            backend_state: "not_installed".to_string(),
            guidance: "未检测到 Tailscale CLI。如需私网或公网安全访问，请先安装 Tailscale（https://tailscale.com/download）并登录，或改用局域网地址 / 自有反向代理。".to_string(),
            ..Default::default()
        };
    };

    let Ok(output) = Command::new(&bin).args(["status", "--json"]).output() else {
        return TailscaleStatus {
            cli_installed: true,
            logged_in: false,
            backend_state: "unavailable".to_string(),
            guidance: "检测到 Tailscale CLI，但无法读取状态。请确认 Tailscale 服务已启动后重试。".to_string(),
            ..Default::default()
        };
    };

    let Ok(val) = serde_json::from_slice::<Value>(&output.stdout) else {
        return TailscaleStatus {
            cli_installed: true,
            logged_in: false,
            backend_state: "unknown".to_string(),
            guidance: "Tailscale 未登录或返回非 JSON 状态。请先运行 `tailscale up` 完成登录。".to_string(),
            ..Default::default()
        };
    };

    let backend_state = val
        .get("BackendState")
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_string();
    let logged_in = backend_state.eq_ignore_ascii_case("Running");
    let tailnet_dns_name = val
        .pointer("/Self/DNSName")
        .and_then(Value::as_str)
        .map(|s| s.trim_end_matches('.').to_string())
        .filter(|s| !s.is_empty());
    let tailnet_ips: Vec<String> = val
        .pointer("/Self/TailscaleIPs")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let (funnel_urls, serve_urls) = if logged_in {
        probe_web_status(&bin)
    } else {
        Default::default()
    };
    let funnel_enabled = !funnel_urls.is_empty();

    let guidance = if !logged_in {
        format!("Tailscale 当前状态为 {backend_state}。请先运行 `tailscale up` 登录账号后再启用私网或 Funnel。")
    } else if funnel_enabled {
        "Tailscale Funnel 已开启，公网访问地址可配合 Bearer 令牌使用。".to_string()
    } else {
        "Tailscale 已登录（私网可用）。仅当您明确同意公网访问（public_access_consent: true）并已启用令牌鉴权时，才会开启 Funnel。".to_string()
    };

    TailscaleStatus {
        cli_installed: true,
        logged_in,
        backend_state,
        tailnet_dns_name,
        tailnet_ips,
        funnel_enabled,
        funnel_urls,
        serve_urls,
        guidance,
    }
}

fn probe_web_status(bin: &str) -> (Vec<String>, Vec<String>) {
    let Ok(output) = Command::new(bin)
        .args(["funnel", "status", "--json"])
        .output()
    else {
        return Default::default();
    };
    if !output.status.success() {
        return Default::default();
    }
    let Ok(val) = serde_json::from_slice::<Value>(&output.stdout) else {
        return Default::default();
    };
    web_endpoints(&val)
}

fn web_endpoints(val: &Value) -> (Vec<String>, Vec<String>) {
    let mut urls = Vec::new();
    let mut private = Vec::new();
    if let Some(web) = val.get("Web").and_then(Value::as_object) {
        let allow_funnel = val.get("AllowFunnel").and_then(Value::as_object);
        for (host_port, config) in web {
            let is_funnel = allow_funnel
                .and_then(|af| af.get(host_port))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let host = host_port.strip_suffix(":443").unwrap_or(host_port);
            if is_funnel {
                urls.push(format!("https://{host}"));
            } else if config.pointer("/Handlers/~1/Proxy").and_then(Value::as_str).is_some_and(|v| !v.is_empty()) {
                private.push(format!("https://{host}"));
            }
        }
    }
    (urls, private)
}

#[test]
fn serve_proxy_does_not_imply_funnel() {
    let (public, private) = web_endpoints(&json!({
        "Web": {
            "private.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:8765"}}},
            "public.ts.net:8443": {},
            "unused.ts.net:443": {}
        },
        "AllowFunnel": {"public.ts.net:8443": true, "private.ts.net:443": false}
    }));
    assert_eq!(public, ["https://public.ts.net:8443"]);
    assert_eq!(private, ["https://private.ts.net"]);
}

#[test]
fn host_tsnet_status_parses_funnel_serve_and_rejects_invalid() {
    let funnel = parse_host_tsnet("funnel", "https://hub.tail000000.ts.net").unwrap();
    assert!(funnel.logged_in);
    assert!(funnel.funnel_enabled);
    assert_eq!(funnel.tailnet_dns_name.as_deref(), Some("hub.tail000000.ts.net"));
    assert_eq!(funnel.funnel_urls, ["https://hub.tail000000.ts.net"]);
    assert!(funnel.serve_urls.is_empty());

    let serve = parse_host_tsnet("SERVE", "https://hub.tail000000.ts.net/").unwrap();
    assert!(serve.logged_in);
    assert!(!serve.funnel_enabled);
    assert!(serve.funnel_urls.is_empty());
    assert_eq!(serve.serve_urls, ["https://hub.tail000000.ts.net"]);

    assert!(parse_host_tsnet("off", "https://hub.tail000000.ts.net").is_none());
    assert!(parse_host_tsnet("funnel", "http://192.168.1.5:8766").is_none());
    assert!(parse_host_tsnet("funnel", "not-a-url").is_none());
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunnelActionOutcome {
    pub ok: bool,
    pub enabled: bool,
    pub funnel_url: Option<String>,
    pub message: String,
    pub tailscale: TailscaleStatus,
}

#[derive(Debug, Clone)]
pub enum NetworkError {
    ConsentRequired(String),
    TokenRequired(String),
    Unavailable(String),
    CommandFailed(String),
}

/// Enable or disable Tailscale Funnel for `local_port`.
/// Enabling strictly requires BOTH `public_access_consent == true` AND
/// `require_token == true` so an unauthenticated backend is never exposed publicly.
pub fn set_tailscale_funnel(
    local_port: u16,
    enable: bool,
    public_access_consent: bool,
    require_token: bool,
) -> Result<FunnelActionOutcome, NetworkError> {
    if enable && !public_access_consent {
        return Err(NetworkError::ConsentRequired(
            "开启 Tailscale Funnel 会将服务暴露到公网，必须明确传入 public_access_consent: true（私网登录不代表同意公网访问）".into(),
        ));
    }
    if enable && !require_token {
        return Err(NetworkError::TokenRequired(
            "开启公网 Funnel 前必须先启用令牌鉴权（require_token=true）并创建 owner 令牌".into(),
        ));
    }

    if host_tsnet_status().is_some() {
        return Err(NetworkError::Unavailable(
            "当前由宿主内置 Tailscale（tsnet）托管，请在宿主设备本机管理 Funnel 开关。".into(),
        ));
    }

    let Some(bin) = find_tailscale_bin() else {
        return Err(NetworkError::Unavailable(
            "未检测到 Tailscale CLI。请先安装并登录 Tailscale，或改用自有 HTTPS 反向代理。".into(),
        ));
    };

    let status = probe_tailscale_status();
    if !status.logged_in {
        return Err(NetworkError::Unavailable(format!(
            "Tailscale 当前未登录（状态：{}）。请先运行 `tailscale up` 登录后再操作 Funnel。",
            status.backend_state
        )));
    }

    let output = if enable {
        Command::new(&bin)
            .args([
                "funnel",
                "--bg",
                &format!("http://127.0.0.1:{local_port}"),
            ])
            .output()
    } else {
        Command::new(&bin).args(["funnel", "reset"]).output()
    }
    .map_err(|e| NetworkError::CommandFailed(format!("执行 tailscale funnel 失败: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err(NetworkError::CommandFailed(format!(
            "tailscale funnel 返回错误: {detail}"
        )));
    }

    let updated = probe_tailscale_status();
    let funnel_url = if enable {
        updated
            .funnel_urls
            .first()
            .cloned()
            .or_else(|| updated.tailnet_dns_name.as_deref().map(|d| format!("https://{d}")))
    } else {
        None
    };

    Ok(FunnelActionOutcome {
        ok: true,
        enabled: enable,
        funnel_url,
        message: if enable {
            "Tailscale Funnel 已启用，请使用生成的 HTTPS 地址连接 MCP".to_string()
        } else {
            "Tailscale Funnel 已关闭".to_string()
        },
        tailscale: updated,
    })
}

pub fn build_network_status(
    store: &Store,
    bind_host: &str,
    bind_port: u16,
    fallback_advertised: &[String],
    require_token: bool,
) -> NetworkStatusReport {
    NetworkStatusReport {
        bind_host: bind_host.to_string(),
        bind_port,
        lan_ipv4s: detect_lan_ipv4s(),
        advertised_urls: load_advertised_urls(store, fallback_advertised),
        require_token,
        tailscale: probe_tailscale_status(),
    }
}

pub fn network_error_json(err: &NetworkError) -> Value {
    match err {
        NetworkError::ConsentRequired(m) => json!({ "code": "public_access_consent_required", "error": m }),
        NetworkError::TokenRequired(m) => json!({ "code": "require_token_required", "error": m }),
        NetworkError::Unavailable(m) => json!({ "code": "tailscale_unavailable", "error": m }),
        NetworkError::CommandFailed(m) => json!({ "code": "tailscale_error", "error": m }),
    }
}
