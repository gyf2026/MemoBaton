//! Remote/local OpenAI-compatible LLM provider and configuration helpers.

mod secrets;

use crate::store::{Store, StoreError, KV_LLM_CONFIG};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::time::Duration;

pub const DEFAULT_LLM_TIMEOUT_SECS: u64 = 120;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct LlmConfig {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default, skip_serializing)]
    pub api_key: String,
    #[serde(default)]
    pub consent: bool,
}

impl std::fmt::Debug for LlmConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmConfig")
            .field("configured", &self.is_configured())
            .finish_non_exhaustive()
    }
}

impl LlmConfig {
    pub fn is_configured(&self) -> bool {
        !self.provider.trim().is_empty() && !self.model.trim().is_empty()
    }

    pub fn requires_consent(&self) -> bool {
        let url = self.effective_base_url();
        !url.is_empty() && !is_loopback_url(&url)
    }

    pub fn effective_base_url(&self) -> String {
        let trimmed = self.base_url.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        match self.provider.trim().to_ascii_lowercase().as_str() {
            "ollama" => "http://127.0.0.1:11434".to_string(),
            "lmstudio" | "lm-studio" => "http://127.0.0.1:1234".to_string(),
            "openai" => "https://api.openai.com/v1".to_string(),
            "openrouter" => "https://openrouter.ai/api/v1".to_string(),
            "glm" | "zhipu" => "https://open.bigmodel.cn/api/paas/v4".to_string(),
            "minimax" => "https://api.minimax.cn/v1".to_string(),
            "deepseek" => "https://api.deepseek.com/v1".to_string(),
            _ => String::new(),
        }
    }

    pub fn validate(&self) -> Result<(), LlmError> {
        self.validate_endpoint(true)
    }

    fn validate_endpoint(&self, require_model: bool) -> Result<(), LlmError> {
        let invalid = || LlmError {
            code: "invalid_input",
            message: "模型配置无效，请检查提供方、名称、服务地址及密钥格式".into(),
        };
        let base = self.effective_base_url();
        let url = reqwest::Url::parse(&base).map_err(|_| invalid())?;
        if self.provider.trim().is_empty() || (require_model && self.model.trim().is_empty())
            || !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || self.api_key.contains(['\r', '\n', '\0'])
        {
            return Err(invalid());
        }
        if !self.consent && self.requires_consent() {
            return Err(LlmError {
                code: "consent_required",
                message: "使用非本机模型前需要明确同意".into(),
            });
        }
        Ok(())
    }

    pub fn from_env() -> Option<Self> {
        let provider = crate::env_var_compat("MEMOBATON_LLM_PROVIDER", "MEMOPHIN_LLM_PROVIDER")?
            .trim()
            .to_string();
        if provider.is_empty() {
            return None;
        }
        let base_url = crate::env_var_compat("MEMOBATON_LLM_BASE_URL", "MEMOPHIN_LLM_BASE_URL")
            .unwrap_or_default()
            .trim()
            .to_string();
        let model = crate::env_var_compat("MEMOBATON_LLM_MODEL", "MEMOPHIN_LLM_MODEL")
            .unwrap_or_default()
            .trim()
            .to_string();
        let api_key = crate::env_var_compat("MEMOBATON_LLM_API_KEY", "MEMOPHIN_LLM_API_KEY")
            .unwrap_or_default()
            .trim()
            .to_string();
        let consent = crate::env_var_compat("MEMOBATON_LLM_CONSENT", "MEMOPHIN_LLM_CONSENT")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        Some(Self {
            provider,
            base_url,
            model,
            api_key,
            consent,
        })
    }

    pub fn sanitized_view(&self) -> serde_json::Value {
        serde_json::json!({
            "configured": self.is_configured(),
            "provider": self.provider,
            "model": self.model,
            "base_url": self.effective_base_url(),
            "has_api_key": !self.api_key.trim().is_empty(),
            "consent": self.consent,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct SavedModel {
    #[serde(flatten)]
    cfg: LlmConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secret_id: Option<String>,
}

pub(crate) enum ModelSetting {
    Unset,
    Disabled,
    Saved(LlmConfig),
}

fn decode(raw: &str) -> Result<SavedModel, StoreError> {
    serde_json::from_str(raw).map_err(|_| StoreError::Io("模型配置损坏，请重新配置或停用".into()))
}

pub(crate) fn read_model_setting(store: &Store) -> Result<ModelSetting, StoreError> {
    let Some(raw) = store.get_kv(KV_LLM_CONFIG)? else {
        return Ok(ModelSetting::Unset);
    };
    // Previous Rust builds wrote an empty string on explicit disable.
    if raw.is_empty() {
        return Ok(ModelSetting::Disabled);
    }
    let SavedModel { mut cfg, secret_id } = decode(&raw)?;
    if !cfg.api_key.is_empty() {
        return Err(StoreError::Io("旧版模型凭据尚未安全迁移".into()));
    }
    if let Some(id) = secret_id {
        cfg.api_key = secrets::read(store, &id, &cfg)?;
    }
    Ok(ModelSetting::Saved(cfg))
}

// Serialize the file + SQLite publish sequence across host requests.
static CONFIG_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn migrate_llm_secret(store: &Store) -> Result<(), StoreError> {
    if store.read_only {
        return Ok(());
    }
    let _guard = CONFIG_WRITE.lock().unwrap();
    let Some(raw) = store.get_kv(KV_LLM_CONFIG)? else {
        return Ok(());
    };
    if !raw.is_empty() {
        let old = decode(&raw)?;
        if !old.cfg.api_key.is_empty() && old.secret_id.is_none() {
            publish(store, Some(&old.cfg), None, Some(&raw))?;
        }
    }
    Ok(())
}

pub fn save_llm_config(store: &Store, cfg: Option<&LlmConfig>) -> Result<(), StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    if let Some(c) = cfg {
        c.validate().map_err(|e| StoreError::Io(e.message))?;
    }
    let _guard = CONFIG_WRITE.lock().unwrap();
    let previous = store
        .get_kv(KV_LLM_CONFIG)?
        .and_then(|s| decode(&s).ok())
        .and_then(|c| c.secret_id);
    publish(store, cfg, previous.as_deref(), None)
}

/// Save a new LLM configuration while keeping the previous `.secrets/` credential file intact
/// so a backup of the prior `app_kv['llm.config']` row remains fully usable on restore.
pub(crate) fn save_llm_config_preserving_previous_secret(
    store: &Store,
    cfg: &LlmConfig,
) -> Result<(), StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    cfg.validate().map_err(|e| StoreError::Io(e.message))?;
    let _guard = CONFIG_WRITE.lock().unwrap();
    publish(store, Some(cfg), None, None)
}

pub(crate) fn extract_secret_id(raw_kv: &str) -> Option<String> {
    decode(raw_kv).ok().and_then(|c| c.secret_id)
}

pub(crate) fn remove_secret_by_id(store: &Store, secret_id: &str) -> Result<(), StoreError> {
    let _guard = CONFIG_WRITE.lock().unwrap();
    secrets::remove(store, secret_id)
}

fn publish(
    store: &Store,
    cfg: Option<&LlmConfig>,
    previous: Option<&str>,
    legacy: Option<&str>,
) -> Result<(), StoreError> {
    let saved = match cfg {
        Some(c) => Some(SavedModel {
            cfg: c.clone(),
            secret_id: if c.api_key.is_empty() {
                None
            } else {
                Some(secrets::write(store, c)?)
            },
        }),
        None => None,
    };
    let result = (|| {
        let raw = match saved.as_ref() {
            Some(model) => serde_json::to_string(model)
                .map_err(|_| StoreError::Io("模型配置编码失败".into()))?,
            None => String::new(),
        };
        match legacy {
            Some(old) => store.replace_legacy_llm_config(old, &raw),
            None => store.set_kv(KV_LLM_CONFIG, &raw),
        }
    })();
    if let Err(e) = result {
        if let Some(id) = saved.and_then(|m| m.secret_id) {
            let _ = secrets::remove(store, &id);
        }
        return Err(e);
    }
    if let Some(id) = previous {
        secrets::remove(store, id)?;
    }
    Ok(())
}

/// Returns true iff `host` is a loopback address (`127.0.0.1`, `::1`, `localhost`, or `127.x.y.z`).
pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim();
    let h = h
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(h);
    if h.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return ip.is_loopback();
    }
    false
}

/// Returns true iff `url` points to a loopback host (rejecting deceptive names like `localhost.evil.com`).
pub fn is_loopback_url(url: &str) -> bool {
    reqwest::Url::parse(url.trim()).ok().is_some_and(|u| {
        matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(is_loopback_host)
    })
}

/// Canonicalizes an LLM base URL for credential-reuse comparison.
/// Lowercases scheme and host, resolves default port, strips trailing path
/// slashes, preserves query and userinfo, and returns `None` for empty strings.
pub fn canonical_llm_endpoint_key(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = reqwest::Url::parse(trimmed) {
        let scheme = parsed.scheme().to_ascii_lowercase();
        let host = parsed
            .host_str()
            .map(|h| h.to_ascii_lowercase())
            .unwrap_or_default();
        let port = parsed
            .port_or_known_default()
            .map(|p| format!(":{p}"))
            .unwrap_or_default();
        let userinfo = if !parsed.username().is_empty() || parsed.password().is_some() {
            match parsed.password() {
                Some(pw) => format!("{}:{}@", parsed.username(), pw),
                None => format!("{}@", parsed.username()),
            }
        } else {
            String::new()
        };
        let path = parsed.path().trim_end_matches('/');
        let query = parsed.query().map(|q| format!("?{q}")).unwrap_or_default();
        return Some(format!("{scheme}://{userinfo}{host}{port}{path}{query}"));
    }
    Some(trimmed.trim_end_matches('/').to_string())
}

/// Returns true iff `existing`'s API key may be reused when saving or testing
/// `(next_provider, next_effective_base_url)`: non-empty existing key, matching
/// provider (case-insensitive), AND matching canonical effective base URL.
pub fn can_reuse_api_key(
    existing: &LlmConfig,
    next_provider: &str,
    next_effective_base_url: &str,
) -> bool {
    if existing.api_key.trim().is_empty() {
        return false;
    }
    let old_provider = existing.provider.trim().to_ascii_lowercase();
    let new_provider = next_provider.trim().to_ascii_lowercase();
    if old_provider.is_empty() || new_provider.is_empty() || old_provider != new_provider {
        return false;
    }
    let old_key = canonical_llm_endpoint_key(&existing.effective_base_url());
    let new_key = canonical_llm_endpoint_key(next_effective_base_url);
    matches!((old_key, new_key), (Some(a), Some(b)) if a == b)
}

/// Normalize an OpenAI-compatible base URL to its `/v1/chat/completions` endpoint.
pub fn normalize_chat_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") || trimmed.ends_with("/v4") {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

/// Strip reasoning `<think>...</think>` blocks emitted by reasoning models.
pub fn strip_think_tags(raw: &str) -> String {
    let mut out = raw.to_string();
    loop {
        let Some(start) = out.find("<think>") else {
            break;
        };
        if let Some(rel_end) = out[start..].find("</think>") {
            let end = start + rel_end + "</think>".len();
            out.replace_range(start..end, "");
        } else {
            out.truncate(start);
            break;
        }
    }
    out.trim().to_string()
}

/// Strip leading/trailing markdown code fences (e.g., ```json ... ```) before JSON parsing.
pub fn strip_code_fences(raw: &str) -> &str {
    let s = raw.trim();
    if let Some(after_open) = s.strip_prefix("```") {
        let body = if let Some(nl) = after_open.find('\n') {
            &after_open[nl + 1..]
        } else {
            after_open
        };
        if let Some(end) = body.rfind("```") {
            return body[..end].trim();
        }
        return body.trim();
    }
    s
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_string(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LlmReply {
    pub text: String,
    pub model: String,
}

#[derive(Debug, Clone)]
pub struct LlmError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for LlmError {}

pub trait LlmProvider: Send + Sync {
    fn is_local(&self) -> bool {
        false
    }
    fn model_name(&self) -> String;
    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        max_tokens: Option<u32>,
        temperature: Option<f32>,
    ) -> BoxFuture<'a, Result<LlmReply, LlmError>>;
}

pub struct OpenAiCompatLlmProvider {
    client: reqwest::Client,
    endpoint: String,
    model: String,
    api_key: Option<String>,
    allowed: Option<Box<dyn Fn() -> bool + Send + Sync>>,
}

/// Shared discovery for explicit OpenAI-compatible endpoints. Caller disables redirects.
pub(crate) async fn openai_model_ids(
    request: reqwest::RequestBuilder,
    api_key: Option<&str>,
) -> Result<Vec<String>, LlmError> {
    let mut request = request.timeout(Duration::from_secs(12));
    if let Some(key) = api_key {
        request = request.bearer_auth(key);
    }
    let failed = || LlmError {
        code: "model_list_unavailable",
        message: "无法获取模型列表，可手动填写模型名称".into(),
    };
    let mut response = request.send().await.map_err(|_| failed())?;
    if !response.status().is_success() {
        return Err(failed());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
        if bytes.len() + chunk.len() > 4 * 1024 * 1024 {
            return Err(failed());
        }
        bytes.extend_from_slice(&chunk);
    }
    let body: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| failed())?;
    let data = body.get("data").and_then(|v| v.as_array()).ok_or_else(failed)?;
    let mut models: Vec<_> = data.iter()
        .filter_map(|row| row.get("id")?.as_str())
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
        .filter(|id| !api_key.is_some_and(|key| id.contains(key)))
        .map(str::to_owned)
        .collect();
    models.sort_unstable();
    models.dedup();
    Ok(models)
}

impl OpenAiCompatLlmProvider {
    pub fn from_config(cfg: &LlmConfig) -> Result<Self, LlmError> {
        Self::for_endpoint(cfg, true)
    }

    fn for_endpoint(cfg: &LlmConfig, require_model: bool) -> Result<Self, LlmError> {
        cfg.validate_endpoint(require_model)?;
        let base = cfg.effective_base_url();
        let model = cfg.model.trim();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(DEFAULT_LLM_TIMEOUT_SECS))
            .build()
            .map_err(|e| LlmError {
                code: "upstream_error",
                message: format!("failed to build HTTP client: {e}"),
            })?;
        let api_key = {
            let k = cfg.api_key.trim();
            if k.is_empty() {
                None
            } else {
                Some(k.to_string())
            }
        };
        Ok(Self {
            client,
            endpoint: normalize_chat_completions_url(&base),
            model: model.to_string(),
            api_key,
            allowed: None,
        })
    }

    /// Explicit discovery uses the chat endpoint's credentials but sends no chat content.
    pub async fn list_models(cfg: &LlmConfig, authorized: impl FnOnce() -> bool) -> Result<Vec<String>, LlmError> {
        let provider = Self::for_endpoint(cfg, false)?;
        let url = format!("{}/models", provider.endpoint.trim_end_matches("/chat/completions"));
        let request = provider.client.get(url);
        if !authorized() {
            return Err(LlmError { code: "authorization_changed", message: "模型授权已变更".into() });
        }
        openai_model_ids(request, provider.api_key.as_deref()).await
    }

    pub fn with_authorization(mut self, check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.allowed = Some(Box::new(check));
        self
    }
}

impl LlmProvider for OpenAiCompatLlmProvider {
    fn is_local(&self) -> bool {
        is_loopback_url(&self.endpoint)
    }
    fn model_name(&self) -> String {
        self.model.clone()
    }

    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        max_tokens: Option<u32>,
        temperature: Option<f32>,
    ) -> BoxFuture<'a, Result<LlmReply, LlmError>> {
        Box::pin(async move {
            let mut payload = serde_json::json!({
                "model": self.model,
                "messages": messages,
                "stream": false,
            });
            if let Some(mt) = max_tokens {
                payload["max_tokens"] = serde_json::json!(mt);
            }
            if let Some(t) = temperature {
                payload["temperature"] = serde_json::json!(t);
            }
            let mut req = self.client.post(&self.endpoint).json(&payload);
            if let Some(key) = &self.api_key {
                req = req.bearer_auth(key);
            }
            if self.allowed.as_ref().is_some_and(|check| !check()) {
                return Err(LlmError {
                    code: "authorization_changed",
                    message: "模型已停用或授权已变更".into(),
                });
            }
            let transport_error = |error: reqwest::Error| LlmError {
                code: "upstream_error",
                message: if error.is_timeout() {
                    format!("模型请求超过 {DEFAULT_LLM_TIMEOUT_SECS} 秒，原文保留待重试")
                } else {
                    "模型请求失败，请检查接入点".into()
                },
            };
            let resp = req.send().await.map_err(transport_error)?;
            let status = resp.status();
            if !status.is_success() {
                return Err(LlmError {
                    code: "upstream_error",
                    message: format!("模型接口返回 HTTP {}", status.as_u16()),
                });
            }
            let text_body = resp.text().await.map_err(transport_error)?;
            let parsed: serde_json::Value =
                serde_json::from_str(&text_body).map_err(|_| LlmError {
                    code: "upstream_error",
                    message: "模型响应不是有效 JSON".into(),
                })?;
            // Never copy URLs, raw replies, or arbitrary provider fields to the queue.
            let reason = parsed.pointer("/choices/0/finish_reason").and_then(|s| s.as_str());
            if matches!(reason, Some("length" | "max_tokens" | "content_filter")) {
                let usage = parsed.pointer("/usage/completion_tokens")
                    .and_then(|v| v.as_u64())
                    .map(|n| format!("，输出 {n} tokens"))
                    .unwrap_or_default();
                let (code, cause) = if reason == Some("content_filter") {
                    ("content_filter", "模型已过滤内容")
                } else {
                    ("output_limit", "模型输出被截断")
                };
                return Err(LlmError {
                    code,
                    message: format!("{cause}（{}{usage}），原文保留待重试", reason.unwrap()),
                });
            }
            let content = parsed
                .pointer("/choices/0/message/content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| LlmError {
                    code: "upstream_error",
                    message: "模型响应缺少 choices[0].message.content".to_string(),
                })?;
            let model = parsed
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or(&self.model)
                .to_string();
            Ok(LlmReply {
                text: content.to_string(),
                model,
            })
        })
    }
}

/// Deterministic mock LLM provider for unit & integration tests.
pub struct MockLlmProvider {
    pub model: String,
    handler: Box<dyn Fn(&[ChatMessage]) -> Result<String, LlmError> + Send + Sync>,
}

impl MockLlmProvider {
    pub fn fixed(model: impl Into<String>, reply: impl Into<String>) -> Self {
        let r = reply.into();
        Self {
            model: model.into(),
            handler: Box::new(move |_| Ok(r.clone())),
        }
    }

    pub fn failing(model: impl Into<String>, message: impl Into<String>) -> Self {
        let m = message.into();
        Self {
            model: model.into(),
            handler: Box::new(move |_| {
                Err(LlmError {
                    code: "upstream_error",
                    message: m.clone(),
                })
            }),
        }
    }

    pub fn with_fn<F>(model: impl Into<String>, f: F) -> Self
    where
        F: Fn(&[ChatMessage]) -> Result<String, LlmError> + Send + Sync + 'static,
    {
        Self {
            model: model.into(),
            handler: Box::new(f),
        }
    }
}

impl LlmProvider for MockLlmProvider {
    fn model_name(&self) -> String {
        self.model.clone()
    }

    fn chat<'a>(
        &'a self,
        messages: &'a [ChatMessage],
        _max_tokens: Option<u32>,
        _temperature: Option<f32>,
    ) -> BoxFuture<'a, Result<LlmReply, LlmError>> {
        let res = (self.handler)(messages).map(|text| LlmReply {
            text,
            model: self.model.clone(),
        });
        Box::pin(async move { res })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_uses_same_base_as_chat_without_requiring_a_model() {
        for (name, base) in [
            ("openai", "https://api.openai.com/v1"),
            ("openrouter", "https://openrouter.ai/api/v1"),
            ("glm", "https://open.bigmodel.cn/api/paas/v4"),
            ("minimax", "https://api.minimax.cn/v1"),
            ("deepseek", "https://api.deepseek.com/v1"),
            ("ollama", "http://127.0.0.1:11434/v1"),
            ("lmstudio", "http://127.0.0.1:1234/v1"),
        ] {
            let cfg = LlmConfig { provider: name.into(), consent: true, ..Default::default() };
            assert!(cfg.validate().is_err());
            cfg.validate_endpoint(false).unwrap();
            assert_eq!(normalize_chat_completions_url(&cfg.effective_base_url()), format!("{base}/chat/completions"));
        }
    }

    #[test]
    fn loopback_and_url_normalization() {
        assert!(is_loopback_url("http://127.0.0.1:11434"));
        assert!(is_loopback_url("http://localhost:1234/v1"));
        assert!(is_loopback_url("http://[::1]:8080"));
        assert!(is_loopback_url("https://127.0.0.2:9000/api"));
        assert!(!is_loopback_url("https://api.openai.com/v1"));
        assert!(!is_loopback_url("http://localhost.evil.com/v1"));
        assert!(!is_loopback_url("http://127.0.0.1.evil.com/v1"));

        assert_eq!(
            normalize_chat_completions_url("http://127.0.0.1:11434"),
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        assert_eq!(
            normalize_chat_completions_url("http://127.0.0.1:11434/"),
            "http://127.0.0.1:11434/v1/chat/completions"
        );
        assert_eq!(
            normalize_chat_completions_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            normalize_chat_completions_url("https://api.openai.com/v1/"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            normalize_chat_completions_url("https://example.com/v1/chat/completions"),
            "https://example.com/v1/chat/completions"
        );
    }

    #[test]
    fn strip_markdown_fences() {
        assert_eq!(
            strip_code_fences("```json\n[{\"title\":\"t\"}]\n```"),
            "[{\"title\":\"t\"}]"
        );
        assert_eq!(
            strip_code_fences("  ```\n{\"ok\":true}\n```  "),
            "{\"ok\":true}"
        );
        assert_eq!(strip_code_fences("{\"ok\":true}"), "{\"ok\":true}");
    }

    #[test]
    fn api_key_reuse_requires_same_provider_and_canonical_endpoint() {
        let existing = LlmConfig {
            provider: "openai".to_string(),
            base_url: "https://API.Example.com:443/v1/".to_string(),
            model: "gpt-4o-mini".to_string(),
            api_key: "sk-secret".to_string(),
            consent: true,
        };
        // Same provider (case-insensitive) + canonical URL (default port, case, trailing slash) -> reuse.
        assert!(can_reuse_api_key(
            &existing,
            "OpenAI",
            "https://api.example.com/v1"
        ));
        assert!(can_reuse_api_key(
            &existing,
            "openai",
            "https://api.example.com:443/v1/"
        ));
        // Different provider -> reject.
        assert!(!can_reuse_api_key(
            &existing,
            "deepseek",
            "https://api.example.com/v1"
        ));
        // Different host -> reject.
        assert!(!can_reuse_api_key(
            &existing,
            "openai",
            "https://evil.example.com/v1"
        ));
        // Different path -> reject.
        assert!(!can_reuse_api_key(
            &existing,
            "openai",
            "https://api.example.com/v2"
        ));
        // Different port -> reject.
        assert!(!can_reuse_api_key(
            &existing,
            "openai",
            "https://api.example.com:8443/v1"
        ));
        // Different scheme -> reject.
        assert!(!can_reuse_api_key(
            &existing,
            "openai",
            "http://api.example.com/v1"
        ));
        // Empty existing key -> reject.
        let empty = LlmConfig {
            api_key: "   ".to_string(),
            ..existing.clone()
        };
        assert!(!can_reuse_api_key(
            &empty,
            "openai",
            "https://api.example.com/v1"
        ));
        // Default provider endpoint match.
        let openai_default = LlmConfig {
            provider: "openai".to_string(),
            base_url: String::new(),
            model: "m".to_string(),
            api_key: "sk-oa".to_string(),
            consent: true,
        };
        assert!(can_reuse_api_key(
            &openai_default,
            "openai",
            "https://api.openai.com/v1/"
        ));
        assert!(!can_reuse_api_key(
            &openai_default,
            "deepseek",
            "https://api.deepseek.com/v1"
        ));
    }
}
