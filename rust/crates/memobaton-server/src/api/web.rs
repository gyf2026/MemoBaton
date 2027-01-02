use super::json_error;
use crate::AppState;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Official Web static file serving + SPA fallback
// ---------------------------------------------------------------------------

fn static_content_type(path: &std::path::Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") | Some("cjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") | Some("webmanifest") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        Some("map") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn is_safe_web_rel(raw_path: &str) -> Option<std::path::PathBuf> {
    let trimmed = raw_path.trim_start_matches('/');
    if trimmed.contains('\0') || trimmed.contains('\\') {
        return None;
    }
    let mut out = std::path::PathBuf::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." || seg.contains('\0') {
            return None;
        }
        out.push(seg);
    }
    Some(out)
}

async fn serve_web_file(
    web_root_canon: &std::path::Path,
    file_path: &std::path::Path,
    is_head: bool,
    cache_control: &'static str,
) -> Option<Response> {
    let canon = std::fs::canonicalize(file_path).ok()?;
    if !canon.starts_with(web_root_canon) || !canon.is_file() {
        return None;
    }
    let bytes = tokio::fs::read(&canon).await.ok()?;
    let mime = static_content_type(&canon);
    let mut resp = if is_head {
        StatusCode::OK.into_response()
    } else {
        (StatusCode::OK, bytes).into_response()
    };
    let hdrs = resp.headers_mut();
    hdrs.insert("content-type", HeaderValue::from_static(mime));
    hdrs.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    hdrs.insert("cache-control", HeaderValue::from_static(cache_control));
    Some(resp)
}

pub(super) async fn static_web_fallback(
    State(state): State<Arc<AppState>>,
    req: Request,
    mobile_dir: Option<std::path::PathBuf>,
) -> Response {
    let path = req.uri().path();
    let is_reserved = path == "/api"
        || path.starts_with("/api/")
        || path == "/mcp"
        || path.starts_with("/mcp/")
        || path == "/oauth"
        || path.starts_with("/oauth/")
        || path.starts_with("/.well-known/");
    if is_reserved {
        return json_error(StatusCode::NOT_FOUND, "not_found", "接口不存在", None);
    }
    let method = req.method();
    if method != axum::http::Method::GET && method != axum::http::Method::HEAD {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let is_head = method == axum::http::Method::HEAD;
    let mobile = path == "/mobile" || path.starts_with("/mobile/");
    let component = if mobile { "mobile" } else { "web" };
    let builtin_dir = if mobile {
        mobile_dir.as_deref().or(state.mobile_dir.as_deref())
    } else {
        state.web_dir.as_deref()
    };
    let roots = memobaton_core::updates::resolve_web_roots(
        &state.data_dir,
        component,
        builtin_dir,
        memobaton_core::RELEASE_VERSION,
    );
    if roots.active.is_none() && roots.builtin.is_none() {
        return json_error(StatusCode::NOT_FOUND, "not_found", "未配置静态 Web 目录", None);
    }

    if path == "/mobile" {
        return axum::response::Redirect::permanent("/mobile/").into_response();
    }
    let path = path.strip_prefix("/mobile/").map_or(path.to_owned(), |rel| format!("/{rel}"));
    let path = path.as_str();
    // Explicitly block encoded traversal tricks before resolving files.
    let lower_path = path.to_ascii_lowercase();
    if lower_path.contains("%2e%2e")
        || lower_path.contains("%5c")
        || lower_path.contains("%00")
        || path.contains("..")
        || path.contains('\\')
    {
        return json_error(StatusCode::BAD_REQUEST, "invalid_path", "非法路径", None);
    }

    let Some(rel) = is_safe_web_rel(path) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid_path", "非法路径", None);
    };

    if !rel.as_os_str().is_empty() {
        let is_asset = path.starts_with("/assets/");
        let cache = if is_asset {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        let search_roots: Vec<&std::path::Path> = if is_asset {
            [roots.active.as_deref(), roots.previous.as_deref(), roots.builtin.as_deref()]
                .into_iter()
                .flatten()
                .collect()
        } else {
            [roots.active.as_deref(), roots.builtin.as_deref()]
                .into_iter()
                .flatten()
                .collect()
        };
        for root_dir in search_roots {
            let Ok(web_root_canon) = std::fs::canonicalize(root_dir) else {
                continue;
            };
            let candidate = web_root_canon.join(&rel);
            if let Some(resp) = serve_web_file(&web_root_canon, &candidate, is_head, cache).await {
                return resp;
            }
        }
        // Do not return index.html for missing static assets with explicit file extensions.
        if is_asset || rel.extension().is_some() {
            return json_error(StatusCode::NOT_FOUND, "not_found", "静态资源不存在", None);
        }
    }

    for root_dir in [roots.active.as_deref(), roots.builtin.as_deref()]
        .into_iter()
        .flatten()
    {
        let Ok(web_root_canon) = std::fs::canonicalize(root_dir) else {
            continue;
        };
        let index_path = web_root_canon.join("index.html");
        if let Some(resp) = serve_web_file(&web_root_canon, &index_path, is_head, "no-cache").await {
            return resp;
        }
    }
    json_error(StatusCode::NOT_FOUND, "not_found", "Web 入口 index.html 缺失", None)
}
