//! Local MCP stdio bridge. One HTTP backend owns the store and checks every call.
use reqwest::{redirect::Policy, Client, StatusCode, Url};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

fn format_http_error(status: StatusCode) -> (i64, String) {
    match status {
        StatusCode::UNAUTHORIZED => (
            -32001,
            "Authentication failed (HTTP 401): check MEMOBATON_TOKEN (or legacy MEMOPHIN_TOKEN)".to_string(),
        ),
        StatusCode::FORBIDDEN => (
            -32002,
            "Access denied (HTTP 403): insufficient scope or blocked origin/header".to_string(),
        ),
        StatusCode::BAD_REQUEST => (
            -32600,
            "Bad request (HTTP 400): backend rejected the JSON-RPC payload".to_string(),
        ),
        s if s.is_server_error() => (
            -32603,
            format!("Backend server error (HTTP {})", s.as_u16()),
        ),
        other => (
            -32001,
            format!("Backend rejected request (HTTP {})", other.as_u16()),
        ),
    }
}

pub fn run(url: &str) -> Result<(), Box<dyn std::error::Error>> {
    let url = validate_url(url)?;
    let token = memobaton_core::env_var_compat("MEMOBATON_TOKEN", "MEMOPHIN_TOKEN")
        .ok_or("MEMOBATON_TOKEN (or legacy MEMOPHIN_TOKEN) required")?;
    if token.trim().is_empty() {
        return Err("empty MEMOBATON_TOKEN".into());
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let client = Client::builder()
        .redirect(Policy::none())
        // stdin may block the single-threaded runtime across a backend restart.
        // Never reuse an idle socket or replay a write after a lost response.
        .pool_max_idle_per_host(0)
        .no_proxy()
        .timeout(std::time::Duration::from_secs(60))
        .build()?;
    let session = memobaton_core::store::generate_uuid_v4();
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            writeln!(
                out,
                "{}",
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}})
            )?;
            out.flush()?;
            continue;
        };
        let response: Result<Value, (i64, String)> = rt.block_on(async {
            let resp = client
                .post(url.clone())
                .bearer_auth(&token)
                .header("mcp-session-id", &session)
                .json(&request)
                .send()
                .await
                .map_err(|_| (-32001, "Backend unavailable (network error)".to_string()))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(format_http_error(status));
            }
            resp.json::<Value>()
                .await
                .map_err(|_| (-32603, "Backend returned invalid JSON".to_string()))
        });
        if let Some(id) = request.get("id") {
            let reply = match response {
                Ok(v) => v,
                Err((code, message)) => {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
                }
            };
            writeln!(out, "{reply}")?;
            out.flush()?;
        }
    }
    Ok(())
}

pub fn validate_url(input: &str) -> Result<Url, &'static str> {
    memobaton_core::network::backend_url(input)
        .filter(|url| url.path() == "/mcp")
        .ok_or("expected HTTPS, loopback or private LAN HTTP endpoint ending in /mcp")
}
