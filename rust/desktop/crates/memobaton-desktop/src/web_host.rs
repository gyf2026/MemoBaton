//! Lightweight loopback-only static host for bundled official `frontend/web/dist`.
//!
//! Used automatically when `memobaton-server` does not advertise `--web-dir`.
//! Proxies ONLY `/api/*`, `/mcp`, `/oauth/*`, and `/.well-known/*` to the single bound local
//! `memobaton-server` origin (no arbitrary URL proxy, redirects disabled, strict path traversal
//! and CSRF origin defense).

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use memobaton_desktop_core::config::is_loopback_host;
use reqwest::redirect::Policy;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

pub const MAX_PROXY_BODY_BYTES: usize = 64 * 1024 * 1024; // 64 MiB (for resource pack installs)

#[derive(Clone)]
struct WebHostState {
    web_dir: PathBuf,
    backend_origin: String,
    client: reqwest::Client,
}

pub fn build_web_host_router(web_dir: PathBuf, backend_origin: String) -> Router {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(120))
        .build()
        .expect("reqwest client init");
    let state = Arc::new(WebHostState {
        web_dir,
        backend_origin: backend_origin.trim_end_matches('/').to_string(),
        client,
    });
    Router::new().fallback(handle_request).with_state(state)
}

pub fn is_proxied_path(path: &str) -> bool {
    path == "/api"
        || path.starts_with("/api/")
        || path == "/mcp"
        || path == "/oauth"
        || path.starts_with("/oauth/")
        || path.starts_with("/.well-known/")
}

/// Validate that a proxied request comes from this `web_host`'s own loopback origin.
/// - Blocks non-loopback `Host` headers (DNS rebinding defense).
/// - If `Origin` is present, requires exact loopback origin match against `Host`.
/// - Returns `Ok(Some(incoming_origin))` if a valid `Origin` header was present,
///   `Ok(None)` if no `Origin` header was sent, or `Err(())` if rejected.
fn verify_same_loopback_origin(headers: &HeaderMap) -> Result<Option<String>, ()> {
    let host_hdr = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let host_url = match host_hdr {
        Some(h) => {
            let parsed = Url::parse(&format!("http://{h}")).map_err(|_| ())?;
            let host_str = parsed.host_str().ok_or(())?;
            if !is_loopback_host(host_str)
                || !parsed.username().is_empty()
                || parsed.password().is_some()
            {
                return Err(());
            }
            Some(parsed)
        }
        None => None,
    };

    let Some(origin_raw) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return Ok(None);
    };
    let origin_url = Url::parse(origin_raw.trim()).map_err(|_| ())?;
    if !matches!(origin_url.scheme(), "http" | "https") {
        return Err(());
    }
    let origin_host = origin_url.host_str().ok_or(())?;
    if !is_loopback_host(origin_host) {
        return Err(());
    }
    let Some(expected_host_url) = host_url else {
        return Err(());
    };
    let host_matches = origin_host.eq_ignore_ascii_case(expected_host_url.host_str().unwrap_or(""));
    let port_matches = origin_url.port_or_known_default() == expected_host_url.port_or_known_default();
    if !host_matches || !port_matches {
        return Err(());
    }
    Ok(Some(origin_url.origin().ascii_serialization()))
}

async fn handle_request(State(state): State<Arc<WebHostState>>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    if is_proxied_path(&path) {
        return proxy_to_local_backend(&state, req).await;
    }
    serve_static(&state.web_dir, &path)
}

async fn proxy_to_local_backend(state: &WebHostState, req: Request) -> Response {
    let incoming_origin = match verify_same_loopback_origin(req.headers()) {
        Ok(o) => o,
        Err(()) => {
            return (
                StatusCode::FORBIDDEN,
                axum::Json(serde_json::json!({
                    "code": "origin_denied",
                    "error": "cross-origin request rejected by local desktop host"
                })),
            )
                .into_response();
        }
    };

    let pq = req
        .uri()
        .path_and_query()
        .map(|v| v.as_str())
        .unwrap_or("/");
    let upstream_url = format!("{}{}", state.backend_origin, pq);
    let method = req.method().clone();
    let headers = req.headers().clone();
    let body_bytes = match axum::body::to_bytes(req.into_body(), MAX_PROXY_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::PAYLOAD_TOO_LARGE, "request too large").into_response(),
    };

    let mut out = state.client.request(method, &upstream_url).body(body_bytes);
    for (name, val) in headers.iter() {
        if matches!(
            name.as_str(),
            "host" | "origin" | "referer" | "connection" | "content-length" | "transfer-encoding"
        ) {
            continue;
        }
        out = out.header(name, val);
    }
    // Rewrite outbound Origin (and same-origin Referer) to match upstream memobaton-server origin.
    if let Some(ref orig) = incoming_origin {
        out = out.header(header::ORIGIN, &state.backend_origin);
        if let Some(referer) = headers.get(header::REFERER).and_then(|v| v.to_str().ok()) {
            if let Some(rest) = referer.strip_prefix(orig.as_str()) {
                out = out.header(header::REFERER, format!("{}{}", state.backend_origin, rest));
            }
        }
    }

    match out.send().await {
        Ok(resp) => {
            let status = resp.status();
            let mut builder = Response::builder().status(status);
            for (k, v) in resp.headers().iter() {
                if matches!(k.as_str(), "transfer-encoding" | "connection") {
                    continue;
                }
                builder = builder.header(k, v);
            }
            let bytes = resp.bytes().await.unwrap_or_default();
            builder
                .body(Body::from(bytes))
                .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
        }
        Err(_) => (
            StatusCode::BAD_GATEWAY,
            "local memobaton-server unreachable",
        )
            .into_response(),
    }
}

fn serve_static(root: &Path, req_path: &str) -> Response {
    let decoded_check = req_path.to_ascii_lowercase();
    if decoded_check.contains("%2e") || decoded_check.contains("%5c") || req_path.contains('\\') {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let rel = req_path.trim_start_matches('/');
    let rel_path = Path::new(rel);
    if rel_path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::RootDir | Component::Prefix(_)))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }

    let candidate = if rel.is_empty() {
        root.join("index.html")
    } else {
        root.join(rel_path)
    };
    let file_path = if candidate.is_file() {
        let Ok(canon_root) = root.canonicalize() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let Ok(canon_file) = candidate.canonicalize() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if !canon_file.starts_with(&canon_root) {
            return StatusCode::FORBIDDEN.into_response();
        }
        canon_file
    } else if !rel.contains('.') {
        // SPA fallback for client-side routes
        root.join("index.html")
    } else {
        return StatusCode::NOT_FOUND.into_response();
    };

    match std::fs::read(&file_path) {
        Ok(bytes) => {
            let mime = mime_for_path(&file_path);
            let mut resp = (StatusCode::OK, bytes).into_response();
            resp.headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            resp
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        _ => "application/octet-stream",
    }
}
