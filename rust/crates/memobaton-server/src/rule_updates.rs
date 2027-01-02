//! Packages carry only text. Never accept a download target or trust root from a client.
use memobaton_core::rule_package::RulePackage;
use ring::signature::{UnparsedPublicKey, ED25519};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const LIMIT: usize = 256_000;
const OFFICIAL: &str =
    "https://github.com/gyf2026/MemoBaton-Rules/releases/latest/download/rules.json";

const PUBLIC_KEY: &str = "cbd1f0c0d9c5a09673edad3c4f77858156138c38e4d100e88b51583a93c89692";
const INTERVAL: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Envelope {
    payload: String,
    sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
}

/// One feed, trust root and check cache per center. Never store previews as active rules.
pub(crate) struct Updates {
    url: Option<reqwest::Url>,
    official: bool,
    pk: Option<String>,
    cache: tokio::sync::Mutex<Option<(std::time::Instant, Option<Envelope>)>>,
}

impl Default for Updates {
    fn default() -> Self {
        let setting = |name| std::env::var_os(name).map(|v| v.into_string().unwrap_or_default());
        Self::new(
            setting("MEMOBATON_RULES_URL"),
            setting("MEMOBATON_RULES_PUBLIC_KEY"),
        )
    }
}

impl Updates {
    fn new(url: Option<String>, key: Option<String>) -> Self {
        let official = url.is_none();
        let url = reqwest::Url::parse(url.as_deref().unwrap_or(OFFICIAL))
            .ok()
            .filter(|url| {
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none()
                    && url.query().is_none()
            });
        let pk = key
            .or_else(|| Some(PUBLIC_KEY.to_owned()))
            .filter(|key| key.len() == 64 && hex::decode(key).is_ok());
        Self {
            url,
            official,
            pk,
            cache: Default::default(),
        }
    }

    pub(crate) fn configured(&self) -> bool {
        self.url.is_some() && self.pk.is_some()
    }

    pub(crate) fn verify(&self, envelope: &Envelope) -> Result<RulePackage, &'static str> {
        envelope.check(self.pk.as_deref())
    }

    pub(crate) async fn download(&self, automatic: bool) -> Option<Envelope> {
        let url = self.url.clone()?;
        let pk = self.pk.as_deref()?;
        let mut cache = self.cache.lock().await;
        if automatic {
            if let Some((checked, result)) = &*cache {
                if checked.elapsed() < INTERVAL {
                    return result.clone();
                }
            }
        }
        // Throttle even on failure or cancellation. Manual checks always bypass the cache.
        *cache = Some((std::time::Instant::now(), None));
        let result = fetch(url, self.official, pk).await;
        *cache = Some((std::time::Instant::now(), result.clone()));
        result
    }
}

impl Envelope {
    fn check(&self, public_key: Option<&str>) -> Result<RulePackage, &'static str> {
        let bytes = self.payload.as_bytes();
        if bytes.len() > LIMIT
            || serde_json::to_vec(self).map_or(true, |v| v.len() > LIMIT)
            || self.sha256 != hex::encode(Sha256::digest(bytes))
        {
            return Err("规则包摘要不匹配");
        }
        match (public_key, &self.signature) {
            (Some(pk), Some(sig)) => {
                let pk = hex::decode(pk).map_err(|_| "无效公钥")?;
                let sig = hex::decode(sig).map_err(|_| "无效签名")?;
                UnparsedPublicKey::new(&ED25519, pk)
                    .verify(bytes, &sig)
                    .map_err(|_| "规则包签名验证失败")?;
            }
            _ => return Err("规则包签名或可信公钥缺失"),
        }
        if !self.payload.trim_start().starts_with('{') {
            return Err("规则包格式不兼容");
        }
        let package: RulePackage = serde_json::from_slice(bytes).map_err(|_| "规则包格式不兼容")?;
        package.validate().map_err(|_| "规则包版本或内容不兼容")?;
        Ok(package)
    }
}

fn release_redirect(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && match url.host_str() {
            Some("github.com") => url
                .path()
                .starts_with("/gyf2026/MemoBaton-Rules/releases/download/"),
            Some("release-assets.githubusercontent.com") => true,
            _ => false,
        }
}

async fn fetch(url: reqwest::Url, official: bool, pk: &str) -> Option<Envelope> {
    // GitHub resolves latest to a tag and then to a short-lived release asset.
    // Administrator-configured URLs retain their no-redirect policy.
    let builder = reqwest::Client::builder();
    #[cfg(test)]
    let builder = builder.no_proxy();
    let client = builder
        .referer(false)
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if official && attempt.previous().len() <= 2 && release_redirect(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .ok()?;
    let mut response = client
        .get(url)
        .header("Cache-Control", "no-cache")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > LIMIT {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let env: Envelope = serde_json::from_slice(&bytes).ok()?;
    env.check(Some(pk)).ok()?;
    Some(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    fn test_pair() -> Ed25519KeyPair {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
    }
    #[tokio::test]
    async fn release_check_requires_valid_signature_and_limits_redirects() {
        use axum::{routing::get, Json, Router};
        use serde_json::json;
        let pair = test_pair();
        let pk = hex::encode(pair.public_key().as_ref());
        let payload = include_str!("../../memobaton-core/src/memory_rules.json");
        let signed = json!({
            "payload": payload, "sha256": hex::encode(Sha256::digest(payload.as_bytes())),
            "signature": hex::encode(pair.sign(payload.as_bytes()).as_ref())
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base =
            reqwest::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let app = Router::new()
            .route("/rules.json", get(move || async move { Json(signed) }))
            .route(
                "/moved",
                get(|| async { axum::response::Redirect::temporary("/rules.json") }),
            );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let url = base.join("/rules.json").unwrap();
        assert!(fetch(url.clone(), true, &pk).await.is_some());
        assert!(fetch(url, true, &"00".repeat(32)).await.is_none());
        for path in ["/missing", "/moved"] {
            assert!(fetch(base.join(path).unwrap(), true, &pk).await.is_none());
        }
        for (url, allowed) in [
            (
                "https://github.com/gyf2026/MemoBaton-Rules/releases/download/v1/rules.json",
                true,
            ),
            (
                "https://release-assets.githubusercontent.com/test?sig=fixture",
                true,
            ),
            (
                "https://github.com/other/repo/releases/download/v1/rules.json",
                false,
            ),
            (
                "https://release-assets.githubusercontent.com.invalid/test",
                false,
            ),
            ("http://release-assets.githubusercontent.com/test", false),
        ] {
            assert_eq!(release_redirect(&url.parse().unwrap()), allowed);
        }
    }

    #[test]
    fn defaults_to_pinned_release_and_never_falls_back_on_misconfiguration() {
        let defaults = Updates::new(None, None);
        assert!(defaults.configured() && defaults.official);
        assert_eq!(defaults.url.unwrap().as_str(), OFFICIAL);
        assert_eq!(
            hex::encode(Sha256::digest(hex::decode(defaults.pk.unwrap()).unwrap())),
            "ecbd477d30dbdbb8cdda9d684b45cd7e7a1e0947a5d684cf2a6bfec622abb729"
        );
        assert!(!Updates::new(None, Some(String::new())).configured());
        assert!(!Updates::new(Some("https://example.invalid/?secret".into()), None).configured());
    }

    #[test]
    fn requires_pinned_signature_for_online_packages() {
        let pair = test_pair();
        let pk = hex::encode(pair.public_key().as_ref());
        let payload = include_str!("../../memobaton-core/src/memory_rules.json").to_owned();
        let mut env = Envelope {
            sha256: hex::encode(Sha256::digest(payload.as_bytes())),
            payload,
            signature: None,
        };
        assert!(env.check(None).is_err());
        assert!(env.check(Some(&pk)).is_err());
        env.signature = Some(hex::encode(pair.sign(env.payload.as_bytes()).as_ref()));
        assert!(env.check(Some(&pk)).is_ok());
        assert!(env.check(None).is_err());
        env.payload.push(' ');
        assert!(env.check(Some(&pk)).is_err());
        env.sha256 = hex::encode(Sha256::digest(env.payload.as_bytes()));
        assert!(env.check(Some(&pk)).is_err());
    }

    #[tokio::test]
    async fn owner_previews_once_then_installs_signed_text_only() {
        use axum::{
            body::{to_bytes, Body},
            http::{HeaderMap, Request},
            routing::get,
            Json, Router,
        };
        use memobaton_core::{rule_package::BUILTIN, rules, store::generate_uuid_v4};
        use serde_json::{json, Value};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        use tower::ServiceExt;

        let pair = test_pair();
        let signed = |value: &Value| {
            let payload = value.to_string();
            json!({"payload":payload, "sha256":hex::encode(Sha256::digest(payload.as_bytes())),
                "signature":hex::encode(pair.sign(payload.as_bytes()).as_ref())})
        };
        let mut package = json!(&*BUILTIN);
        package["edition"] = json!(BUILTIN.edition + 1);
        package["guidance"] = json!({"agent.resume.zh":"fixture"});
        let envelope = signed(&package);
        let result = envelope.clone();
        let hits = Arc::new(AtomicUsize::new(0));
        let count = hits.clone();
        let mock = Router::new().route(
            "/",
            get(move |headers: HeaderMap, body: String| async move {
                assert!(body.is_empty());
                for key in ["authorization", "cookie", "x-memophin-admin", "referer"] {
                    assert!(!headers.contains_key(key));
                }
                count.fetch_add(1, Ordering::SeqCst);
                Json(result)
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let dir = std::env::temp_dir().join(generate_uuid_v4());
        let state = crate::AppState::new(&crate::ServerConfig {
            data_dir: dir.clone(),
            require_token: true,
            port: 0,
            ..Default::default()
        })
        .unwrap();
        let mut updates = Updates::new(None, Some(hex::encode(pair.public_key().as_ref())));
        updates.url = Some(url.parse().unwrap());
        let mut state = Arc::into_inner(state).expect("isolated rule update fixture");
        state.rule_updates = updates;
        let state = Arc::new(state);
        state
            .store
            .insert_token("owner", "owner", &["owner"], "console")
            .unwrap();
        state
            .store
            .insert_token("reader", "reader", &["memory:read"], "console")
            .unwrap();
        let router = crate::api::build_router(state.clone());
        let request = |token: &str, body: Value| {
            let router = router.clone();
            let builder = if body.get("expected_version").is_some() {
                Request::put("/api/admin/rules")
            } else {
                Request::post("/api/admin/rules/check")
            };
            let req = builder
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("x-memophin-admin", "1")
                .body(Body::from(body.to_string()))
                .unwrap();
            async move {
                let resp = router.oneshot(req).await.unwrap();
                (
                    resp.status().as_u16(),
                    serde_json::from_slice::<Value>(
                        &to_bytes(resp.into_body(), 1_000_000).await.unwrap(),
                    )
                    .unwrap(),
                )
            }
        };
        let automatic = || request("owner", json!({"automatic":{}}));
        assert_eq!(request("reader", json!({"automatic":{}})).await.0, 403);
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        let (first, second) = tokio::join!(automatic(), automatic());
        assert_eq!(first, (200, envelope.clone()));
        assert_eq!(first, second);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(request("owner", json!({"official":{}})).await.0, 200);
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        // Age the cache without sleeping or contacting the public feed.
        let day = std::time::Duration::from_secs(24 * 3600);
        assert_eq!(INTERVAL, day);
        state.rule_updates.cache.lock().await.as_mut().unwrap().0 -= day;
        assert_eq!(automatic().await, first);
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        let current = || rules::get_rules(&state.store).unwrap();
        assert_eq!(current().version, 0);
        let install = |env: &Value| request("owner", json!({"package":env,"expected_version":0}));
        let mut bad = envelope.clone();
        bad["signature"] = json!("00".repeat(64));
        assert_eq!(install(&bad).await.0, 400);
        for extra in [
            json!({"permissions":["owner"]}),
            json!({"guidance":{"code.run.zh":"x"}}),
            json!({"guidance":{"agent.admin.zh":"x".repeat(16385)}}),
        ] {
            let mut invalid = package.clone();
            invalid
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            assert_eq!(install(&signed(&invalid)).await.0, 400);
        }
        assert_eq!(current().version, 0);
        assert_eq!(install(&envelope).await.0, 200);
        assert_eq!(
            rules::guidance(&state.store, "agent.resume.zh").as_deref(),
            Some("fixture")
        );
        assert_eq!(install(&envelope).await.0, 409);
        server.abort();
        let _ = server.await;
        assert_eq!(request("owner", json!({"official":{}})).await.0, 502);
        assert_eq!(automatic().await, (200, Value::Null));
        assert_eq!(current().package.edition, BUILTIN.edition + 1);
        assert_eq!(
            request(
                "owner",
                json!({"expected_version":1,"restore_package":"previous"})
            )
            .await
            .0,
            200
        );
        assert_eq!(current().package, *BUILTIN);
        state.plugins.stop_all_workers();
        drop(router);
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
