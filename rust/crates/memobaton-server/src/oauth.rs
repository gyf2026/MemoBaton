//! Issuer-bound MCP OAuth clients. Owner approves an exact redirect and
//! a limited identity. Each new grant requires approval. Never persist bearer secrets.
//! Restart invalidates grants. Static and OAuth credentials are disjoint.
pub(crate) mod dynamic;
use crate::{api::resolve_owner_auth, AppState};
use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    Form, Json,
};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use memobaton_core::{
    llm::is_loopback_host,
    store::{generate_uuid_v4, hash_token, mint_token, Principal},
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Grants {
    grants: HashMap<String, Grant>,
    pool: dynamic::Pool,
}
impl Grants {
    fn issue_code(
        &mut self,
        issuer: String,
        a: Authorize,
        principal: Principal,
        dynamic: Option<dynamic::Binding>,
    ) -> String {
        let code = mint_token();
        self.grants.insert(
            a.client_id,
            Grant {
                issuer,
                principal,
                redirect: a.redirect_uri,
                dynamic,
                expires: Instant::now() + Duration::from_secs(60),
                phase: Phase::Code {
                    digest: hash_token(&code),
                    challenge: a.code_challenge,
                },
            },
        );
        code
    }

    fn has_capacity(&mut self, now: Instant) -> bool {
        self.grants.retain(|_, g| g.expires > now);
        self.grants.len() < 128
    }
}
struct Grant {
    dynamic: Option<dynamic::Binding>,
    issuer: String,
    principal: Principal,
    redirect: String,
    expires: Instant,
    phase: Phase,
}
enum Phase {
    Code {
        digest: String,
        challenge: String,
    },
    Active {
        code: String,
        access: String,
        access_until: Instant,
        refresh: String,
        spent: Vec<String>,
    },
}

pub(crate) fn issuers(s: &AppState) -> Vec<String> {
    let mut bases = Vec::new();
    if !s.plugins.is_enabled("mcp_http") || !s.effective_require_token() {
        return bases;
    }
    if is_loopback_host(&s.host_bind) {
        let host = if s.host_bind == "::1" {
            "[::1]"
        } else {
            &s.host_bind
        };
        bases.push(format!("http://{host}:{}", s.port));
    }
    bases.extend(remote_issuers(s));
    bases
}

fn remote_issuers(s: &AppState) -> Vec<String> {
    let mut bases = Vec::new();
    for raw in s.effective_advertised_urls() {
        let Some(url) = memobaton_core::network::backend_url(&raw) else {
            continue;
        };
        if url.scheme() == "https"
            && url.path() == "/"
            && !url.host_str().is_some_and(is_loopback_host)
        {
            let origin = url.origin().ascii_serialization();
            if !bases.contains(&origin) {
                bases.push(origin);
            }
        }
    }
    bases
}

// Removing an advertised origin also retires its grants if later re-added.
pub(crate) fn prune_remote(s: &AppState) {
    let mut db = s.oauth.lock().unwrap();
    let bases = remote_issuers(s);
    db.pool.prune(&bases);
    for dynamic::SavedClient { id, issuer, .. } in dynamic::saved(s) {
        if !issuer.starts_with("http://") && !bases.contains(&issuer) {
            dynamic::delete(s, &id);
        }
    }
    db.grants
        .retain(|_, g| g.issuer.starts_with("http://") || bases.contains(&g.issuer));
}

// TLS terminates at the operator's proxy. Host selects a configured authority
// (including port), never a new issuer. Ignore all forwarded host headers.
pub(crate) fn request_issuer(s: &AppState, headers: &HeaderMap) -> Option<String> {
    let host = headers.get("host")?.to_str().ok()?;
    issuers(s).into_iter().find(|base| {
        let Some((scheme, authority)) = base.split_once("://") else {
            return false;
        };
        authority.eq_ignore_ascii_case(host)
            || (scheme == "https"
                && Url::parse(base).is_ok_and(|url| url.port().is_none())
                && host
                    .strip_suffix(":443")
                    .is_some_and(|h| h.eq_ignore_ascii_case(authority)))
    })
}
fn invalid(kind: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error":kind}))).into_response()
}
// OAuth delegates an existing identity in full. Never drop sensitive scopes
// from a mixed grant to make it appear eligible.
fn oauth_principal(s: &AppState, id: i64) -> Option<Principal> {
    let p = s.store.principal_by_id(id).ok()??;
    if p.all_projects()
        || p.scopes.iter().any(|scope| {
            matches!(scope.as_str(), "all_projects" | "recording:upload" | "audio:upload")
                || (scope.starts_with("transcript:") && scope != "transcript:read")
        })
    {
        return None;
    }
    Some(p)
}

fn fresh(s: &AppState, g: &Grant) -> bool {
    g.expires > Instant::now() && oauth_principal(s, g.principal.id).as_ref() == Some(&g.principal)
}
pub fn verify(s: &AppState, headers: &HeaderMap, token: &str) -> Option<Principal> {
    let base = request_issuer(s, headers)?;
    let hash = hash_token(token);
    let db = s.oauth.lock().ok()?;
    db.grants.values().find_map(|g| match &g.phase {
        Phase::Active {
            access,
            access_until,
            ..
        } if g.issuer == base
            && &hash == access
            && *access_until > Instant::now()
            && fresh(s, g) =>
        {
            Some(g.principal.clone())
        }
        _ => None,
    })
}

pub async fn protected(State(s): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(base) = request_issuer(&s, &headers) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Json(json!({"resource":format!("{base}/mcp"),"authorization_servers":[base],"bearer_methods_supported":["header"]})).into_response()
}
pub async fn metadata(State(s): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(base) = request_issuer(&s, &headers) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut metadata = json!({"issuer":base,"authorization_endpoint":format!("{base}/oauth/authorize"),
    "token_endpoint":format!("{base}/oauth/token"),"response_types_supported":["code"],
    "grant_types_supported":["authorization_code","refresh_token"],"token_endpoint_auth_methods_supported":["none"],
    "code_challenge_methods_supported":["S256"]});
    if base.starts_with("https://") {
        metadata["registration_endpoint"] = json!(format!("{base}/oauth/register"));
        metadata["token_endpoint_auth_methods_supported"] = json!(["none", "client_secret_basic"]);
        metadata["scopes_supported"] = json!(["mcp"]);
    }
    Json(metadata).into_response()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Register {
    client_id: Option<String>,
    issuer: Option<String>,
    token_id: i64,
    redirect_uri: String,
}
#[derive(Deserialize)]
pub struct RegistrationOptions {
    web_consent: Option<bool>,
}
pub async fn register(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(options): Query<RegistrationOptions>,
    Json(r): Json<Register>,
) -> Response {
    let bases = issuers(&s);
    if bases.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Err(e) = resolve_owner_auth(&s, &headers, true) {
        return e;
    }
    let issuer = r.issuer.clone().unwrap_or_else(|| bases[0].clone());
    let Some(p) = oauth_principal(&s, r.token_id) else {
        return invalid("invalid_grant");
    };
    if p.client == "oauth" {
        return invalid("invalid_grant");
    }
    if !valid_redirect(&r.redirect_uri) {
        return invalid("invalid_redirect_uri");
    }
    let mut db = s.oauth.lock().unwrap();
    if !issuers(&s).contains(&issuer) {
        return invalid("invalid_target");
    }
    // A reverse proxy may host Web even when web_dir is absent.
    let web = options.web_consent.unwrap_or(s.web_dir.is_some());
    let Ok(result) = db.pool.register_manual(&s, r, issuer, p, web) else {
        return invalid("invalid_grant");
    };
    ([("cache-control", "no-store")], Json(result)).into_response()
}
fn valid_redirect(raw: &str) -> bool {
    if raw.len() > 2048 {
        return false;
    }
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    url.as_str() == raw
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.query().is_none()
        && url.port() != Some(0)
        && (url.scheme() == "https"
            || (url.scheme() == "http" && url.host_str().is_some_and(is_loopback_host)))
}

#[derive(Deserialize, PartialEq)]
pub struct Authorize {
    client_id: String,
    redirect_uri: String,
    response_type: String,
    code_challenge: String,
    code_challenge_method: String,
    state: String,
    resource: String,
    scope: Option<String>,
}
fn valid_request(a: &Authorize, base: &str, dynamic: bool) -> bool {
    a.response_type == "code"
        && a.code_challenge_method == "S256"
        && a.code_challenge.len() == 43
        && URL_SAFE_NO_PAD.decode(&a.code_challenge).is_ok()
        && a.resource == format!("{base}/mcp")
        && !a.state.is_empty()
        && a.state.len() <= 1024
        && (a.scope.as_deref().unwrap_or("").is_empty()
            || (dynamic && a.scope.as_deref() == Some("mcp")))
}
fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
pub async fn consent(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(a): Query<Authorize>,
) -> Response {
    let Some(base) = request_issuer(&s, &headers) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    s.oauth.lock().unwrap().pool.start(&s, &base, a)
}
fn pin_form(a: &Authorize, p: &Principal) -> Response {
    let page = format!(
        r#"<!doctype html><html lang="zh"><meta charset="utf-8"><title>MemoBaton · MCP 授权</title>
    <main><h1>授权 Agent 使用记忆</h1><p>连接身份 {}，客户端 {}</p><p>回调地址 {}</p><p>授权范围 {}</p><p>来源限制 {}</p>
    <p>请核对地址及权限，仅输入管理端为本次接入生成的一次性确认码。关闭页面即可取消。</p>
    <form method="post"><input type="password" name="approval_secret" required autocomplete="off"><button>同意授权</button></form></main></html>"#,
        esc(&p.name),
        esc(&a.client_id),
        esc(&a.redirect_uri),
        esc(&p.scopes.join(", ")),
        esc(&json!(p.allowed_sources).to_string())
    );
    (
        [
            ("cache-control", "no-store"),
            ("referrer-policy", "same-origin"),
            (
                "content-security-policy",
                "default-src 'none'; frame-ancestors 'none'; base-uri 'none'",
            ),
        ],
        Html(page),
    )
        .into_response()
}
#[derive(Deserialize)]
pub struct Approval {
    approval_secret: String,
}
pub async fn approve(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(a): Query<Authorize>,
    Form(form): Form<Approval>,
) -> Response {
    let Some(base) = request_issuer(&s, &headers) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if headers.get("origin").and_then(|h| h.to_str().ok()) != Some(&base) {
        return invalid("invalid_request");
    }
    let mut db = s.oauth.lock().unwrap();
    let Some(p) = db.pool.check_pin(&s, &base, &a, &form.approval_secret) else {
        return invalid("invalid_request");
    };
    if !db.grants.contains_key(&a.client_id) && !db.has_capacity(Instant::now()) {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    db.pool.remove(&a.client_id);
    let mut url = Url::parse(&a.redirect_uri).unwrap();
    url.query_pairs_mut()
        .append_pair("state", &a.state)
        .append_pair("iss", &base);
    let code = db.issue_code(base, a, p, None);
    url.query_pairs_mut().append_pair("code", &code);
    (
        [
            ("cache-control", "no-store"),
            ("referrer-policy", "no-referrer"),
        ],
        Redirect::to(url.as_str()),
    )
        .into_response()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    client_id: Option<String>,
    scope: Option<String>,
    grant_type: String,
    resource: Option<String>,
    code: Option<String>,
    code_verifier: Option<String>,
    redirect_uri: Option<String>,
    refresh_token: Option<String>,
}
pub async fn exchange(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(r): Form<Exchange>,
) -> Response {
    let Some(base) = request_issuer(&s, &headers) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if r.resource.is_some_and(|v| v != format!("{base}/mcp")) {
        return invalid("invalid_target");
    }
    let bad_client = || {
        if headers.contains_key("authorization") {
            (
                StatusCode::UNAUTHORIZED,
                [("www-authenticate", r#"Basic realm="oauth""#)],
                Json(json!({"error":"invalid_client"})),
            )
                .into_response()
        } else {
            invalid("invalid_client")
        }
    };
    // Our generated IDs and Basic secrets only contain unreserved ASCII.
    let basic = if let Some(header) = headers.get("authorization") {
        let Some((scheme, encoded)) = header.to_str().ok().and_then(|h| h.split_once(' ')) else {
            return bad_client();
        };
        let decoded = STANDARD
            .decode(encoded)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok());
        let Some((id, secret)) = decoded.as_deref().and_then(|v| v.split_once(':')) else {
            return bad_client();
        };
        if !scheme.eq_ignore_ascii_case("basic") || r.client_id.as_deref().is_some_and(|v| v != id)
        {
            return bad_client();
        }
        Some((id.to_owned(), hash_token(secret)))
    } else {
        None
    };
    let Some(id) = basic.as_ref().map(|v| &v.0).or(r.client_id.as_ref()) else {
        return bad_client();
    };
    let mut db = s.oauth.lock().unwrap();
    let Some(g) = db.grants.get_mut(id) else {
        return if basic.is_some() {
            bad_client()
        } else {
            invalid("invalid_grant")
        };
    };
    if g.dynamic.as_ref().and_then(|d| d.secret_hash.as_ref()) != basic.as_ref().map(|v| &v.1) {
        return bad_client();
    }
    if g.issuer != base || !fresh(&s, g) {
        return invalid("invalid_grant");
    }
    let now = Instant::now();
    if let Some(scope) = r.scope {
        if g.dynamic.is_none() || r.grant_type != "refresh_token" || scope != "mcp" {
            return invalid("invalid_scope");
        }
    }
    let can_refresh = g.dynamic.as_ref().is_none_or(|d| d.refresh);
    if !can_refresh && r.grant_type == "refresh_token" {
        return invalid("invalid_grant");
    }
    let (code, spent) = match (&mut g.phase, r.grant_type.as_str()) {
        (Phase::Code { digest, challenge }, "authorization_code") => {
            let v = r.code_verifier.unwrap_or_default();
            if r.redirect_uri.as_ref() != Some(&g.redirect)
                || r.code.map(|c| hash_token(&c)).as_ref() != Some(digest)
                || !(43..=128).contains(&v.len())
                || !v
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
                || URL_SAFE_NO_PAD.encode(Sha256::digest(v.as_bytes())) != *challenge
            {
                return invalid("invalid_grant");
            }
            g.expires = now + Duration::from_secs(if can_refresh { 86400 } else { 900 });
            (digest.clone(), Vec::new())
        }
        (
            Phase::Active {
                refresh,
                spent,
                code,
                ..
            },
            "refresh_token",
        ) => {
            let digest = hash_token(&r.refresh_token.unwrap_or_default());
            if spent.contains(&digest) || spent.len() >= 256 {
                g.expires = now;
                return invalid("invalid_grant");
            }
            if *refresh != digest {
                return invalid("invalid_grant");
            }
            spent.push(digest);
            (code.clone(), std::mem::take(spent))
        }
        (Phase::Active { code, .. }, "authorization_code") => {
            if r.code.map(|c| hash_token(&c)).as_ref() == Some(code) {
                g.expires = now;
            }
            return invalid("invalid_grant");
        }
        _ => return invalid("invalid_grant"),
    };
    let access = format!("lko_{}", mint_token());
    let refresh = format!("lkr_{}", mint_token());
    let lifetime = 900.min(g.expires.duration_since(now).as_secs());
    g.phase = Phase::Active {
        access: hash_token(&access),
        refresh: hash_token(&refresh),
        access_until: now + Duration::from_secs(lifetime),
        spent,
        code,
    };
    let mut body = json!({"access_token":access,"expires_in":lifetime,"token_type":"Bearer"});
    if can_refresh {
        body["refresh_token"] = json!(refresh);
    }
    (
        [("cache-control", "no-store"), ("pragma", "no-cache")],
        Json(body),
    )
        .into_response()
}

pub(crate) fn clients(s: &AppState) -> Value {
    let db = s.oauth.lock().unwrap();
    let items: Vec<_> = dynamic::saved(s).into_iter().map(|c| {
        let authorized = db.grants.get(&c.id).is_some_and(|g| matches!(g.phase,Phase::Active{..}) && fresh(s,g));
        json!({"client_id":c.id,"issuer":c.issuer,"token_id":c.token_id,"redirect_uri":c.redirect,"authorized":authorized})
    }).collect();
    json!({"clients":items,"window":"current_process","dynamic_registrations":"persistent","manual_registrations":"persistent"})
}
pub(crate) fn delete_client(s: &AppState, id: &str) -> bool {
    let mut db = s.oauth.lock().unwrap();
    if !dynamic::delete(s, id) {
        return false;
    }
    db.pool.remove(id);
    db.grants.remove(id);
    true
}

pub(crate) fn forget_identity(s: &AppState, id: i64) {
    let mut db = s.oauth.lock().unwrap();
    db.grants.retain(|_, g| g.principal.id != id);
    db.pool.forget_identity(id);
}
