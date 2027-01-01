//! Local pairing (`memobaton-server pair-local --json`) and remote one-time
//! `#pair=` link parsing, preview (`GET /api/pair/preview`), and claim (`POST /api/pair/claim`).
//!
//! Security guarantees:
//! - Secrets are wrapped in `RedactedSecret` so `Debug`/`Display` never print tokens.
//! - URL fragment (`#pair=...`) is stripped locally and NEVER transmitted as a URL/query.
//! - Redirects are disabled (`reqwest::redirect::Policy::none()`).
//! - Public plaintext HTTP pairing links are rejected.

use crate::config::{is_loopback_host, validate_server_url, TargetMode};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use std::time::Duration;
use thiserror::Error;
use url::Url;

pub const PAIR_SECRET_HEADER: &str = "x-memobaton-pair-secret";
const LEGACY_PAIR_SECRET_HEADER: &str = "x-memophin-pair-secret";

/// Wrapper that prevents accidental token leakage in logs or debug formatting.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedSecret(String);

impl RedactedSecret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Debug, Error)]
pub enum PairingError {
    #[error("invalid pairing link: {0}")]
    InvalidLink(String),
    #[error("pairing link expired, invalid, or already used")]
    ExpiredOrUsed,
    #[error("pairing conflict: {0}")]
    Conflict(String),
    #[error("pairing server unreachable: {0}")]
    Network(String),
    #[error("pairing HTTP error {status}: {message}")]
    Http { status: u16, message: String },
    #[error("local pair-local CLI failed: {0}")]
    LocalCli(String),
    #[error("invalid pairing response: {0}")]
    InvalidResponse(String),
}

/// Result of parsing a one-time `#pair=` link. Never exposes the secret via `Debug`.
#[derive(Debug, Clone)]
pub struct PairingLinkParts {
    /// Canonical origin URL, e.g. `https://mem.example.com` or `http://127.0.0.1:18781`.
    pub server_url: String,
    /// Origin-safe URL stripped of `#pair=` fragment.
    pub sanitized_url: String,
    /// One-time secret extracted from `#pair=<secret>` (redacted in `Debug`).
    pub secret: RedactedSecret,
    pub inferred_mode: TargetMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingPreview {
    pub instance_id: String,
    #[serde(default)]
    pub purpose: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

/// Claimed remote pairing result. Tokens are redacted in `Debug`.
#[derive(Debug, Clone)]
pub struct PairingResult {
    pub server_url: String,
    pub instance_id: String,
    pub device_name: String,
    pub display_name: String,
    pub purpose: String,
    pub scopes: Vec<String>,
    pub recording_token: RedactedSecret,
    pub mode: TargetMode,
}

/// Output of `memobaton-server --data-dir <dir> pair-local --json`.
/// Tokens are wrapped in `RedactedSecret` so logs never leak them.
#[derive(Debug, Clone)]
pub struct LocalPairResult {
    pub ready: bool,
    pub instance_id: String,
    pub console_token: RedactedSecret,
    pub recording_token: RedactedSecret,
}

/// Parse a one-time `#pair=<secret>` URL strictly, stripping the fragment locally.
pub fn parse_pairing_link(raw_input: &str) -> Result<PairingLinkParts, PairingError> {
    let trimmed = raw_input.trim();
    let url = Url::parse(trimmed).map_err(|e| PairingError::InvalidLink(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(PairingError::InvalidLink(
            "only http and https URLs are accepted".into(),
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(PairingError::InvalidLink(
            "credentials inside pairing URL are forbidden".into(),
        ));
    }
    let host = url
        .host_str()
        .ok_or_else(|| PairingError::InvalidLink("missing host".into()))?;
    let loopback = is_loopback_host(host);
    let server_url = validate_server_url(&url.origin().ascii_serialization(), TargetMode::Remote)
        .map_err(|err| PairingError::InvalidLink(err.to_string()))?;
    if url.query().is_some() {
        return Err(PairingError::InvalidLink("unexpected pairing query".into()));
    }

    let fragment = url
        .fragment()
        .ok_or_else(|| PairingError::InvalidLink("missing #pair= fragment".into()))?;

    let mut secret_value: Option<String> = None;
    for part in fragment.split('&') {
        if let Some(val) = part.strip_prefix("pair=") {
            secret_value = Some(val.trim().to_string());
            break;
        }
    }
    let secret_str = secret_value
        .filter(|s| s.len() >= 16 && s.len() <= 256)
        .filter(|s| {
            s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .ok_or_else(|| PairingError::InvalidLink("invalid or missing pair secret".into()))?;

    let mut sanitized = url.clone();
    sanitized.set_fragment(None);
    let sanitized_url = sanitized.to_string();

    Ok(PairingLinkParts {
        server_url,
        sanitized_url,
        secret: RedactedSecret::new(secret_str),
        inferred_mode: if loopback {
            TargetMode::Local
        } else {
            TargetMode::Remote
        },
    })
}

fn build_pairing_client(url: &str) -> Result<reqwest::Client, PairingError> {
    crate::config::http_client_builder_for_url(url)
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|e| PairingError::Network(e.to_string()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubProbeResult {
    Online { hub_name: Option<String> },
    Unauthorized,
    Offline,
}

/// Probe a remote hub's live reachability and auth validity via
/// `POST /api/context/get_my_permissions`, returning its `hub_name` when online.
pub async fn probe_remote_hub(server_url: &str, token: &str) -> HubProbeResult {
    let base = server_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return HubProbeResult::Offline;
    }
    let token = token.trim();
    if token.is_empty() {
        return HubProbeResult::Unauthorized;
    }
    let Ok(client) = crate::config::http_client_builder_for_url(base)
        .timeout(Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return HubProbeResult::Offline;
    };
    let url = format!("{base}/api/context/get_my_permissions");
    match client
        .post(&url)
        .bearer_auth(token)
        .json(&serde_json::json!({}))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let hub_name = resp
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|body| {
                    body.get("hub_name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                });
            HubProbeResult::Online { hub_name }
        }
        Ok(resp)
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED
                || resp.status() == reqwest::StatusCode::FORBIDDEN =>
        {
            HubProbeResult::Unauthorized
        }
        _ => HubProbeResult::Offline,
    }
}

/// Fetch the hub's own display name (`hub_name`) using an authorized bearer token.
/// Returns `None` if unreachable, unauthorized, or if the hub has no custom name configured.
pub async fn fetch_hub_name(server_url: &str, token: &str) -> Option<String> {
    match probe_remote_hub(server_url, token).await {
        HubProbeResult::Online { hub_name } => hub_name,
        _ => None,
    }
}

/// Preview a one-time pairing link WITHOUT consuming it (`GET /api/pair/preview`).
pub async fn preview_pairing_link(raw_input: &str) -> Result<PairingPreview, PairingError> {
    let parts = parse_pairing_link(raw_input)?;
    let client = build_pairing_client(&parts.server_url)?;
    let url = format!("{}/api/pair/preview", parts.server_url);
    let resp = client
        .get(&url)
        .header(PAIR_SECRET_HEADER, parts.secret.expose())
        .header(LEGACY_PAIR_SECRET_HEADER, parts.secret.expose())
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|e| PairingError::Network(e.to_string()))?;

    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
        return Err(PairingError::ExpiredOrUsed);
    }
    if status == reqwest::StatusCode::CONFLICT {
        let msg = resp.text().await.unwrap_or_default();
        return Err(PairingError::Conflict(msg));
    }
    if !status.is_success() {
        let msg = resp.text().await.unwrap_or_default();
        return Err(PairingError::Http {
            status: status.as_u16(),
            message: msg,
        });
    }
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| PairingError::InvalidResponse(e.to_string()))?;
    parse_preview_json(&body)
}

/// Redeem a one-time pairing link (`POST /api/pair/claim`).
/// Sends `secret` in the JSON body (required by `memobaton-server`) and `X-MemoBaton-Pair-Secret`
/// header for compatibility. Never follows redirects and never logs secrets.
pub async fn claim_pairing_link(
    raw_input: &str,
    expected_device_name: Option<&str>,
) -> Result<PairingResult, PairingError> {
    claim_pairing_link_expected(raw_input, expected_device_name, None, None).await
}

/// Redeem a one-time pairing link with explicit expected purpose and instance ID.
/// Required by `memobaton-server` when claiming `mobile_client` owner/management links.
pub async fn claim_pairing_link_expected(
    raw_input: &str,
    expected_device_name: Option<&str>,
    expected_purpose: Option<&str>,
    expected_instance_id: Option<&str>,
) -> Result<PairingResult, PairingError> {
    let parts = parse_pairing_link(raw_input)?;
    let client = build_pairing_client(&parts.server_url)?;
    let url = format!("{}/api/pair/claim", parts.server_url);
    let mut payload = serde_json::json!({
        "secret": parts.secret.expose(),
    });
    if let Some(name) = expected_device_name.map(str::trim).filter(|s| !s.is_empty()) {
        payload["device_name"] = serde_json::Value::String(name.to_string());
    }
    if let Some(purpose) = expected_purpose.map(str::trim).filter(|s| !s.is_empty()) {
        payload["expected_purpose"] = serde_json::Value::String(purpose.to_string());
    }
    if let Some(instance_id) = expected_instance_id.map(str::trim).filter(|s| !s.is_empty()) {
        payload["expected_instance_id"] = serde_json::Value::String(instance_id.to_string());
    }
    let resp = client
        .post(&url)
        .header(PAIR_SECRET_HEADER, parts.secret.expose())
        .header(LEGACY_PAIR_SECRET_HEADER, parts.secret.expose())
        .header("accept", "application/json")
        .json(&payload)
        .send()
        .await
        .map_err(|e| PairingError::Network(e.to_string()))?;

    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
        return Err(PairingError::ExpiredOrUsed);
    }
    if status == reqwest::StatusCode::CONFLICT {
        let msg = resp.text().await.unwrap_or_default();
        return Err(PairingError::Conflict(msg));
    }
    if !status.is_success() {
        let msg = resp.text().await.unwrap_or_default();
        return Err(PairingError::Http {
            status: status.as_u16(),
            message: msg,
        });
    }

    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| PairingError::InvalidResponse(e.to_string()))?;

    let instance_id = body
        .get("instance_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PairingError::InvalidResponse("missing instance_id".into()))?
        .to_string();

    let token = body
        .get("token")
        .or_else(|| body.get("recording_token"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PairingError::InvalidResponse("missing token".into()))?
        .to_string();
    if body
        .get("token")
        .and_then(|v| v.as_str())
        .is_some_and(|t| t.chars().any(|c| c.is_control() || c.is_whitespace()))
    {
        return Err(PairingError::InvalidResponse(
            "token contains invalid whitespace or control characters".into(),
        ));
    }

    let device_name = body
        .get("token_name")
        .or_else(|| body.get("name"))
        .or_else(|| body.get("device_name"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("desktop-recorder")
        .to_string();

    let display_name = body
        .get("display_name")
        .or_else(|| body.get("name"))
        .or_else(|| body.get("device_name"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&device_name)
        .to_string();

    let purpose = body
        .get("purpose")
        .and_then(|v| v.as_str())
        .unwrap_or("recording")
        .to_string();

    let scopes = body
        .get("scopes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();

    Ok(PairingResult {
        server_url: parts.server_url,
        instance_id,
        device_name,
        display_name,
        purpose,
        scopes,
        recording_token: RedactedSecret::new(token),
        mode: parts.inferred_mode,
    })
}

fn parse_preview_json(body: &serde_json::Value) -> Result<PairingPreview, PairingError> {
    if body.get("valid").and_then(|v| v.as_bool()) == Some(false) {
        let reason = body
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("invalid");
        return match reason {
            "instance_mismatch" => Err(PairingError::Conflict(
                "pairing link belongs to a different instance".into(),
            )),
            _ => Err(PairingError::ExpiredOrUsed),
        };
    }
    let instance_id = body
        .get("instance_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PairingError::InvalidResponse("missing instance_id in preview".into()))?
        .to_string();
    let purpose = body
        .get("purpose")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let name = body
        .get("display_name")
        .or_else(|| body.get("name"))
        .or_else(|| body.get("device_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let scopes = body
        .get("scopes")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    let expires_at = body
        .get("expires_at")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);
    Ok(PairingPreview {
        instance_id,
        purpose,
        name,
        scopes,
        expires_at,
    })
}

/// Run `memobaton-server --data-dir <dir> pair-local --json` for a trusted local host.
/// Reuses valid existing tokens via environment variables without putting tokens in argv or logs.
pub fn pair_local_cli(
    server_bin: &Path,
    data_dir: &Path,
    existing_console: Option<&str>,
    existing_recording: Option<&str>,
) -> Result<LocalPairResult, PairingError> {
    let mut cmd = crate::server::server_command(server_bin);
    cmd.arg("--data-dir")
        .arg(data_dir)
        .arg("pair-local")
        .arg("--json");

    if let Some(tok) = existing_console.filter(|s| !s.trim().is_empty()) {
        let trimmed = tok.trim();
        cmd.env("MEMOBATON_EXISTING_CONSOLE_TOKEN", trimmed);
        cmd.env("MEMOPHIN_EXISTING_CONSOLE_TOKEN", trimmed);
    }
    if let Some(tok) = existing_recording.filter(|s| !s.trim().is_empty()) {
        let trimmed = tok.trim();
        cmd.env("MEMOBATON_EXISTING_RECORDING_TOKEN", trimmed);
        cmd.env("MEMOPHIN_EXISTING_RECORDING_TOKEN", trimmed);
    }

    let output = cmd
        .output()
        .map_err(|e| PairingError::LocalCli(format!("failed to invoke memobaton-server: {e}")))?;

    if !output.status.success() {
        // Do NOT include stdout in error messages because pair-local stdout contains secrets.
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(PairingError::LocalCli(format!(
            "pair-local exited with {}: {}",
            output.status,
            stderr.trim()
        )));
    }

    let body: serde_json::Value = serde_json::from_slice(&output.stdout).map_err(|_| {
        PairingError::InvalidResponse("pair-local returned invalid JSON (output redacted)".into())
    })?;

    let ready = body.get("ready").and_then(|v| v.as_bool()).unwrap_or(false);
    let instance_id = body
        .get("instance_id")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PairingError::InvalidResponse("pair-local missing instance_id".into()))?
        .to_string();
    let console_token = body
        .get("console_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PairingError::InvalidResponse("pair-local missing console_token".into()))?
        .to_string();
    let recording_token = body
        .get("recording_token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PairingError::InvalidResponse("pair-local missing recording_token".into()))?
        .to_string();

    Ok(LocalPairResult {
        ready,
        instance_id,
        console_token: RedactedSecret::new(console_token),
        recording_token: RedactedSecret::new(recording_token),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::StatusCode, routing::post, Json, Router};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn probe_remote_hub_reports_online_unauthorized_and_offline() {
        let app = Router::new().route(
            "/api/context/get_my_permissions",
            post(|headers: axum::http::HeaderMap| async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth == "Bearer ok-token" {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({ "hub_name": "Office Hub" })),
                    )
                } else {
                    (StatusCode::UNAUTHORIZED, Json(serde_json::json!({})))
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        assert_eq!(
            probe_remote_hub(&base, "ok-token").await,
            HubProbeResult::Online {
                hub_name: Some("Office Hub".to_string())
            }
        );
        assert_eq!(
            probe_remote_hub(&base, "bad-token").await,
            HubProbeResult::Unauthorized
        );

        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = closed.local_addr().unwrap();
        drop(closed);
        assert_eq!(
            probe_remote_hub(&format!("http://{closed_addr}"), "ok-token").await,
            HubProbeResult::Offline
        );
    }
}
