//! Manual registrations link an existing grant. Dynamic clients only get a
//! dedicated identity after approval. Both use the same consent pool.
use super::*;
use axum::extract::Path;
use memobaton_core::store::{to_iso, StoreError};
use std::collections::VecDeque;

const MAX_REGISTRATIONS: usize = 64;
const PER_MINUTE: usize = 16;
const LIFETIME: Duration = Duration::from_secs(600);

#[derive(Default)]
pub(super) struct Pool {
    clients: HashMap<String, Registration>,
    recent: VecDeque<Instant>,
    requests: HashMap<String, Consent>,
}

#[derive(serde::Serialize, Deserialize)]
struct Registration {
    token_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    linked: Option<Principal>,
    #[serde(skip)]
    pin_hash: Option<String>,
    last_redirect: String,
    #[serde(skip, default = "Instant::now")]
    expires: Instant,
    issuer: String,
    name: String,
    redirects: Vec<String>,
    secret_hash: Option<String>,
    refresh: bool,
}

struct Consent {
    expires: Instant,
    issuer: String,
    handle: String,
    request: Authorize,
    preview: Option<(i64, Preview)>,
}

#[derive(Clone, PartialEq)]
struct Preview {
    scopes: Vec<String>,
    sources: Option<Vec<String>>,
}

pub(super) struct Binding {
    pub secret_hash: Option<String>,
    pub refresh: bool,
}

const PREFIX: &str = "oauth.registration.v1.";

// The token row is the revocation authority. A saved registration without
// its original live principal can never silently mint a replacement.
fn identity(s: &AppState, c: &Registration) -> Option<Principal> {
    let p = oauth_principal(s, c.token_id?)?;
    match &c.linked {
        Some(original) if p.client != "oauth" && original == &p => Some(p),
        None if p.client == "oauth" => Some(p),
        _ => None,
    }
}

fn load(s: &AppState, id: &str) -> Option<Registration> {
    let raw = s.store.get_kv(&format!("{PREFIX}{id}")).ok()??;
    serde_json::from_str(&raw).ok()
}

impl Pool {
    pub fn register_manual(
        &mut self,
        s: &AppState,
        r: Register,
        issuer: String,
        p: Principal,
        web: bool,
    ) -> Result<Value, StoreError> {
        let renew = r.client_id.is_some();
        let id = r.client_id.unwrap_or_else(generate_uuid_v4);
        let mut c = Registration {
            token_id: Some(p.id),
            name: p.name.clone(),
            linked: Some(p.clone()),
            last_redirect: r.redirect_uri.clone(),
            redirects: vec![r.redirect_uri],
            issuer,
            expires: Instant::now() + LIFETIME,
            secret_hash: None,
            refresh: true,
            pin_hash: None,
        };
        if renew {
            let old = load(s, &id).ok_or(StoreError::InvalidGrant)?;
            if old.linked != c.linked
                || old.token_id != c.token_id
                || old.issuer != c.issuer
                || old.redirects != c.redirects
            {
                return Err(StoreError::InvalidGrant);
            }
        } else {
            persist(s, &id, &c, &p.scopes, None)?;
        }
        let mut result = json!({"client_id":id,"expires_in":LIFETIME.as_secs(),"issuer":c.issuer});
        self.remove(&id);
        if !web {
            let pin = mint_token();
            c.pin_hash = Some(hash_token(&pin));
            result["approval_secret"] = json!(pin);
            self.clients.insert(id, c);
        }
        Ok(result)
    }

    pub fn check_pin(
        &mut self,
        s: &AppState,
        base: &str,
        a: &Authorize,
        pin: &str,
    ) -> Option<Principal> {
        self.clean(Instant::now());
        let c = self.clients.get(&a.client_id)?;
        if c.pin_hash.as_ref()? != &hash_token(pin)
            || c.issuer != base
            || c.last_redirect != a.redirect_uri
            || !valid_request(a, base, false)
        {
            return None;
        }
        identity(s, c)
    }
}

fn preview_grant(s: &AppState, issuer: &Principal, c: &Registration) -> Result<Preview, Response> {
    if c.token_id.is_none() {
        return Ok(Preview {
            scopes: crate::api::agent_preset(s, issuer, "both")?,
            sources: None,
        });
    }
    let p = identity(s, c).ok_or_else(|| invalid("invalid_grant"))?;
    if c.linked.is_none() && valid_oauth_category_scopes(&p.scopes).is_none() {
        return Err(invalid("invalid_grant"));
    }
    Ok(Preview { scopes: p.scopes, sources: p.allowed_sources })
}

fn persist(
    s: &AppState,
    id: &str,
    c: &Registration,
    scopes: &[String],
    preview: Option<&Preview>,
) -> Result<Principal, StoreError> {
    if s.store.read_only {
        return Err(StoreError::ReadOnly);
    }
    let now = to_iso(chrono::Utc::now());
    let key = format!("{PREFIX}{id}");
    // Create a dedicated identity and registration atomically for new dynamic clients.
    let token_id = s.store.with_conn_mut(|conn| {
        let tx = conn.transaction()?;
        if c.token_id.is_none() || c.linked.is_some() {
            // A token can also be revoked by the CLI, MCP or backup restore.
            // Reclaim its inactive metadata before checking the durable quota.
            tx.execute(
                "DELETE FROM app_kv WHERE key GLOB 'oauth.registration.v1.*'
                 AND NOT EXISTS (SELECT 1 FROM tokens t
                   WHERE t.id=json_extract(app_kv.value,'$.token_id')
                   AND COALESCE(t.revoked_at,'')='')",
                [],
            )?;
            let count: i64 = tx.query_row(
                "SELECT count(*) FROM app_kv WHERE key GLOB 'oauth.registration.v1.*'",
                [],
                |r| r.get(0),
            )?;
            if count >= 128 {
                return Err(StoreError::InvalidGrant);
            }
        }
        let token_id = if let Some(tid) = c.token_id {
            // Recheck inside the write transaction so a concurrent edit or revocation wins.
            let live = memobaton_core::store::principal_snapshot(&tx, tid)?
                .ok_or(StoreError::InvalidGrant)?;
            if let Some(original) = &c.linked {
                if original != &live {
                    return Err(StoreError::InvalidGrant);
                }
            } else {
                let expected = preview.ok_or(StoreError::InvalidGrant)?;
                if live.client != "oauth" || live.scopes != expected.scopes
                    || live.allowed_sources != expected.sources
                {
                    return Err(StoreError::InvalidGrant);
                }
                if live.scopes != scopes {
                    tx.execute(
                        "UPDATE tokens SET scopes=? WHERE id=?",
                        (json!(scopes).to_string(), tid),
                    )?;
                }
            }
            tid
        } else {
            let name = format!("oauth-{}", id.replace('-', ""));
            tx.execute(
                "INSERT INTO tokens(name,hash,scopes,created_at,client,via)
                 VALUES (?,?,?,?,'oauth','agent-preset-v1')",
                [
                    &name,
                    &hash_token(&mint_token()),
                    &json!(scopes).to_string(),
                    &now,
                ],
            )?;
            tx.last_insert_rowid()
        };
        let mut value = json!(c);
        value["token_id"] = json!(token_id);
        tx.execute(
            "INSERT INTO app_kv(key,value,updated_at) VALUES (?,?,?)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
            [&key, &value.to_string(), &now],
        )?;
        tx.commit()?;
        Ok(token_id)
    })?;
    oauth_principal(s, token_id)
        .filter(|p| {
            p.scopes == scopes
                && match &c.linked {
                    Some(original) => original == p,
                    None => p.client == "oauth" && preview.is_some_and(|v| v.sources == p.allowed_sources),
                }
        })
        .ok_or(StoreError::InvalidGrant)
}

pub(super) struct SavedClient {
    pub id: String,
    pub issuer: String,
    pub token_id: i64,
    pub manual: bool,
    pub redirect: String,
    pub name: String,
}

pub(crate) fn labels(s: &AppState) -> HashMap<i64, Value> {
    saved(s)
        .into_iter()
        .filter(|client| !client.manual)
        .filter_map(|client| {
            let url = Url::parse(&client.redirect).ok()?;
            let host = url.host_str()?;
            Some((
                client.token_id,
                json!({"client_name": client.name, "callback_host": host}),
            ))
        })
        .collect()
}

pub(super) fn saved(s: &AppState) -> Vec<SavedClient> {
    s.store
        .with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT k.key, k.value, t.id FROM app_kv k
             JOIN tokens t ON t.id=json_extract(k.value,'$.token_id')
             WHERE k.key GLOB 'oauth.registration.v1.*'
               AND COALESCE(t.revoked_at,'')=''",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            let mut result = Vec::new();
            for row in rows {
                let (key, value, tid) = row?;
                if let Ok(c) = serde_json::from_str::<Registration>(&value) {
                    result.push(SavedClient {
                        id: key[PREFIX.len()..].to_owned(),
                        issuer: c.issuer,
                        token_id: tid,
                        manual: c.linked.is_some(),
                        redirect: c.last_redirect,
                        name: c.name,
                    });
                }
            }
            Ok(result)
        })
        .unwrap_or_default()
}

pub(super) fn delete(s: &AppState, id: &str) -> bool {
    if s.store.read_only {
        return false;
    }
    let key = format!("{PREFIX}{id}");
    s.store.with_conn_mut(|conn| {
        let tx = conn.transaction()?;
        let raw: String = tx.query_row("SELECT value FROM app_kv WHERE key=?", [&key], |r| r.get(0))?;
        let c: Registration = serde_json::from_str(&raw).map_err(|_|StoreError::InvalidGrant)?;
        if c.linked.is_none() {
            tx.execute(
                "UPDATE tokens SET revoked_at=? WHERE id=? AND client='oauth' AND COALESCE(revoked_at,'')=''",
                (to_iso(chrono::Utc::now()), c.token_id.ok_or(StoreError::InvalidGrant)?),
            )?;
        }
        tx.execute("DELETE FROM app_kv WHERE key=?", [&key])?;
        tx.commit()?;
        Ok(true)
    }).unwrap_or(false)
}

impl Pool {
    pub fn prune(&mut self, bases: &[String]) {
        self.clients
            .retain(|_, c| c.issuer.starts_with("http://") || bases.contains(&c.issuer));
        self.requests
            .retain(|_, c| c.issuer.starts_with("http://") || bases.contains(&c.issuer));
    }

    fn clean(&mut self, now: Instant) {
        self.clients.retain(|id, c| {
            if c.expires <= now {
                self.requests.remove(id);
                return false;
            }
            true
        });
        self.requests.retain(|_, c| c.expires > now);
        self.recent
            .retain(|t| now.duration_since(*t) < Duration::from_secs(60));
    }

    fn find(&mut self, base: &str, handle: &str) -> Option<&mut Consent> {
        self.clean(Instant::now());
        self.requests
            .values_mut()
            .find(|c| c.issuer == base && c.handle == handle)
    }

    pub fn forget_identity(&mut self, id: i64) {
        self.clients.retain(|key, c| {
            if c.token_id == Some(id) {
                self.requests.remove(key);
                return false;
            }
            true
        });
    }

    pub fn remove(&mut self, id: &str) {
        self.clients.remove(id);
        self.requests.remove(id);
    }

    pub fn start(&mut self, s: &AppState, base: &str, a: Authorize) -> Response {
        self.clean(Instant::now());
        if !self.clients.contains_key(&a.client_id) {
            let Some(mut saved) = load(s, &a.client_id) else {
                return invalid("invalid_client");
            };
            saved.expires = Instant::now() + LIFETIME;
            self.clients.insert(a.client_id.clone(), saved);
        }
        let client = &self.clients[&a.client_id];
        if client.token_id.is_some() && identity(s, client).is_none() {
            return invalid("invalid_client");
        }
        if client.issuer != base
            || !client.redirects.contains(&a.redirect_uri)
            || !valid_request(&a, base, client.linked.is_none())
        {
            return invalid("invalid_request");
        }
        if let Some(p) = client.linked.as_ref().filter(|_| client.pin_hash.is_some()) {
            return pin_form(&a, p);
        }
        let expires = client.expires;
        self.begin(base, a, expires)
    }

    fn begin(&mut self, base: &str, a: Authorize, expires: Instant) -> Response {
        if let Some(previous) = self.requests.get(&a.client_id) {
            if previous.request != a {
                // Never retarget a handle when replacing an abandoned request.
                if previous.request.state == a.state
                    || previous.request.code_challenge == a.code_challenge
                {
                    return invalid("invalid_request");
                }
                self.requests.remove(&a.client_id);
            }
        }
        let consent = self
            .requests
            .entry(a.client_id.clone())
            .or_insert_with(|| Consent {
                issuer: base.to_owned(),
                expires: expires.min(Instant::now() + LIFETIME),
                handle: generate_uuid_v4(),
                request: a,
                preview: None,
            });
        // The fragment carries no credential. It stays on the issuer's Web app
        // across login and selects one immutable authorization request.
        (
            [
                ("cache-control", "no-store"),
                ("referrer-policy", "no-referrer"),
            ],
            Redirect::to(&format!("{base}/oauth-consent#{}", consent.handle)),
        )
            .into_response()
    }
}

#[derive(Deserialize)]
pub(crate) struct Metadata {
    redirect_uris: Vec<String>,
    client_name: Option<String>,
    token_endpoint_auth_method: Option<String>,
    scope: Option<String>,
    grant_types: Option<Vec<String>>,
    response_types: Option<Vec<String>>,
}

pub(crate) async fn register(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(data): Json<Metadata>,
) -> Response {
    let Some(base) = request_issuer(&s, &headers).filter(|b| b.starts_with("https://")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !(1..=32).contains(&data.redirect_uris.len())
        || !data.redirect_uris.iter().all(|r| valid_redirect(r))
    {
        return invalid("invalid_redirect_uri");
    }
    let name = data.client_name.as_deref().unwrap_or("").trim();
    let method = data
        .token_endpoint_auth_method
        .as_deref()
        .unwrap_or("client_secret_basic");
    let grants = data
        .grant_types
        .unwrap_or_else(|| vec!["authorization_code".into(), "refresh_token".into()]);
    if name.chars().count() > 80
        || name.chars().any(char::is_control)
        || !matches!(method, "none" | "client_secret_basic")
        || !matches!(data.scope.as_deref(), None | Some("mcp") | Some(""))
        || data.response_types.is_some_and(|r| r != ["code"])
        || !grants.iter().any(|g| g == "authorization_code")
        || grants
            .iter()
            .any(|g| !matches!(g.as_str(), "authorization_code" | "refresh_token"))
    {
        return invalid("invalid_client_metadata");
    }
    let mut db = s.oauth.lock().unwrap();
    let now = Instant::now();
    let pool = &mut db.pool;
    pool.clean(now);
    if pool
        .clients
        .values()
        .filter(|c| c.token_id.is_none())
        .count()
        >= MAX_REGISTRATIONS
        || pool.recent.len() >= PER_MINUTE
    {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    if !issuers(&s).contains(&base) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let id = generate_uuid_v4();
    let mut out = json!({
        "client_id": id, "client_id_issued_at": chrono::Utc::now().timestamp(),
        "client_name": name, "redirect_uris": data.redirect_uris,
        "response_types":["code"], "grant_types": grants,
        "token_endpoint_auth_method":method, "scope":"mcp"
    });
    let secret_hash = (method == "client_secret_basic").then(|| {
        let secret = mint_token();
        out["client_secret"] = json!(secret);
        out["client_secret_expires_at"] = json!(0);
        hash_token(&secret)
    });
    pool.recent.push_back(now);
    pool.clients.insert(
        id,
        Registration {
            token_id: None,
            linked: None,
            pin_hash: None,
            last_redirect: String::new(),
            issuer: base,
            name: name.into(),
            redirects: data.redirect_uris,
            expires: now + LIFETIME,
            secret_hash,
            refresh: grants.iter().any(|g| g == "refresh_token"),
        },
    );
    (
        StatusCode::CREATED,
        [("cache-control", "no-store")],
        Json(out),
    )
        .into_response()
}

fn owner(s: &AppState, headers: &HeaderMap, write: bool) -> Result<(String, Principal), Response> {
    let Some(base) = request_issuer(s, headers) else {
        return Err(StatusCode::NOT_FOUND.into_response());
    };
    if write && headers.get("origin").and_then(|h| h.to_str().ok()) != Some(&base) {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    let Some(p) = resolve_owner_auth(s, headers, write)? else {
        return Err(StatusCode::UNAUTHORIZED.into_response());
    };
    if p.allowed_sources.is_some() {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    Ok((base, p))
}

pub(crate) async fn lookup(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(handle): Path<String>,
) -> Response {
    let (base, issuer) = match owner(&s, &headers, false) {
        Ok(pair) => pair,
        Err(e) => return e,
    };
    let mut db = s.oauth.lock().unwrap();
    let Some(consent) = db.pool.find(&base, &handle) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let id = consent.request.client_id.clone();
    let Some(client) = db.pool.clients.get(&id) else {
        return invalid("invalid_client");
    };
    let grant = match preview_grant(&s, &issuer, client) {
        Ok(grant) => grant,
        Err(e) => return e,
    };
    let name = client.name.clone();
    let linked = client
        .linked
        .as_ref()
        .map(|p| json!({"token_id":p.id,"allowed_sources":p.allowed_sources}));
    let consent = db.pool.requests.get_mut(&id).unwrap();
    if consent
        .preview
        .as_ref()
        .is_some_and(|(owner, previous)| *owner != issuer.id || previous != &grant)
    {
        return invalid("invalid_request");
    }
    consent.preview = Some((issuer.id, grant.clone()));
    let mut body = json!({
        "client_id":id, "client_name":name, "scopes":grant.scopes, "allowed_sources":grant.sources,
        "issuer":base, "redirect_uri":consent.request.redirect_uri,
        "expires_in":consent.expires.saturating_duration_since(Instant::now()).as_secs()
    });
    if let Some(linked) = linked {
        body["linked_grant"] = linked;
    }
    ([("cache-control", "no-store")], Json(body)).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    action: String,
    #[serde(default)]
    scopes: Option<Vec<String>>,
}

fn valid_oauth_category_scopes(raw: &[String]) -> Option<Vec<String>> {
    const ALLOWED: &[&str] = &[
        "project:read",
        "project:write",
        "commitments:read",
        "commitments:write",
        "activity:read",
        "activity:write",
        "transcript:read",
        "profile:read",
        "profile:write",
        "delete:own",
    ];
    let mut out = Vec::new();
    for s in raw {
        let trimmed = s.trim();
        if !ALLOWED.contains(&trimmed) {
            return None;
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

pub(crate) async fn decide(
    State(s): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(handle): Path<String>,
    Json(decision): Json<Decision>,
) -> Response {
    let (base, issuer) = match owner(&s, &headers, true) {
        Ok(pair) => pair,
        Err(e) => return e,
    };
    let mut db = s.oauth.lock().unwrap();
    let Some(consent) = db.pool.find(&base, &handle) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some((owner_id, preview)) = &consent.preview else {
        return invalid("invalid_request");
    };
    if issuer.id != *owner_id {
        return invalid("invalid_request");
    }
    let preview = preview.clone();
    let a = &consent.request;
    let id = a.client_id.clone();
    let mut callback = Url::parse(&a.redirect_uri).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("state", &a.state)
        .append_pair("iss", &base);
    match decision.action.as_str() {
        "deny" => {
            db.pool.requests.remove(&id);
            callback
                .query_pairs_mut()
                .append_pair("error", "access_denied");
        }
        "approve" => {
            if !db.grants.contains_key(&id) && !db.has_capacity(Instant::now()) {
                return StatusCode::TOO_MANY_REQUESTS.into_response();
            }
            let redirect = db.pool.requests[&id].request.redirect_uri.clone();
            let Some(client) = db.pool.clients.get_mut(&id) else {
                return invalid("invalid_client");
            };
            let grant = match preview_grant(&s, &issuer, client) {
                Ok(grant) => grant,
                Err(e) => return e,
            };
            if preview != grant || client.expires <= Instant::now() {
                return invalid("invalid_request");
            }
            let effective_scopes = if client.linked.is_none() {
                match decision.scopes.as_deref() {
                    Some(requested) => match valid_oauth_category_scopes(requested) {
                        Some(valid) => valid,
                        None => return invalid("invalid_scope"),
                    },
                    None => grant.scopes,
                }
            } else {
                grant.scopes
            };
            client.last_redirect = redirect.clone();
            let principal = if let Some(p) = &client.linked {
                p.clone()
            } else {
                match persist(&s, &id, client, &effective_scopes, Some(&preview)) {
                    Ok(p) => p,
                    Err(_) => return invalid("invalid_grant"),
                }
            };
            let client = db.pool.clients.remove(&id).unwrap();
            let dynamic = client.linked.is_none().then_some(Binding {
                secret_hash: client.secret_hash,
                refresh: client.refresh,
            });
            let request = db.pool.requests.remove(&id).unwrap().request;
            crate::api::audit_best_effort(&s, &issuer.name, "oauth.authorize", &principal.name, "");
            let code = db.issue_code(base, request, principal, dynamic);
            callback.query_pairs_mut().append_pair("code", &code);
        }
        _ => return invalid("invalid_request"),
    }
    (
        [("cache-control", "no-store")],
        Json(json!({"redirect_uri":callback.as_str()})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_allows_only_transcript_read() {
        let read = String::from("transcript:read");
        assert!(valid_oauth_category_scopes(std::slice::from_ref(&read)).is_some());
        for scope in ["transcript:write", "transcript:future", "audio:upload", "owner"] {
            assert!(valid_oauth_category_scopes(&[read.clone(), scope.into()]).is_none());
        }
    }

    use crate::{api::build_router, ServerConfig};

    #[tokio::test]
    async fn expired_consent_cannot_mint_an_identity_over_http() {
        let dir = std::env::temp_dir().join(format!("oauth-{}", generate_uuid_v4()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = "https://mcp.example";
        let s = AppState::new(&ServerConfig {
            data_dir: dir.clone(),
            port: addr.port(),
            require_token: true,
            advertised_urls: vec![base.into()],
            ..Default::default()
        })
        .unwrap();
        s.store
            .insert_token("owner", "fixture", &["owner"], "test")
            .unwrap();
        let router = build_router(s.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let redirect = "https://client.example/cb";
        let register = || {
            http.post(format!("http://{addr}/oauth/register"))
                .header("host", "mcp.example")
                .json(&json!({"redirect_uris":[redirect]}))
        };
        let client: Value = register().send().await.unwrap().json().await.unwrap();
        let id = client["client_id"].as_str().unwrap();
        let response = http
            .get(format!("http://{addr}/oauth/authorize"))
            .header("host", "mcp.example")
            .query(&[
                ("client_id", id),
                ("redirect_uri", redirect),
                ("response_type", "code"),
                ("state", "s"),
                ("code_challenge_method", "S256"),
                ("code_challenge", &"A".repeat(43)),
                ("resource", "https://mcp.example/mcp"),
            ])
            .send()
            .await
            .unwrap();
        let handle = response.headers()["location"]
            .to_str()
            .unwrap()
            .split_once('#')
            .unwrap()
            .1;
        let endpoint = format!("http://{addr}/api/admin/oauth/consent/{handle}");
        assert_eq!(
            http.get(&endpoint)
                .header("host", "mcp.example")
                .bearer_auth("fixture")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        // Simulate elapsed time without a debug route or a production TTL override.
        s.oauth
            .lock()
            .unwrap()
            .pool
            .clients
            .get_mut(id)
            .unwrap()
            .expires = Instant::now();
        let result = http
            .post(&endpoint)
            .header("host", "mcp.example")
            .header("origin", base)
            .header("x-memobaton-admin", "1")
            .bearer_auth("fixture")
            .json(&json!({"action":"approve"}))
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::NOT_FOUND);
        assert!(s.oauth.lock().unwrap().pool.clients.is_empty());
        assert_eq!(s.store.list_tokens().unwrap().len(), 1);
        for _ in 0..MAX_REGISTRATIONS {
            s.oauth.lock().unwrap().pool.recent.clear();
            assert_eq!(
                register().send().await.unwrap().status(),
                StatusCode::CREATED
            );
        }
        assert_eq!(
            register().send().await.unwrap().status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        task.abort();
        let _ = task.await;
        s.plugins.stop_all_workers();
        drop(s);
        let _ = std::fs::remove_dir_all(dir);
    }
}
