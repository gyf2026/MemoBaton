//! ASR provider trait boundary and C-ABI FFI contract stub.
//!
//! This module deliberately avoids linking `sherpa-onnx` directly in P0 so the
//! Memo Core binary stays self-contained and easy to cross-compile for Android
//! arm64. It defines the stable Rust boundary and documents the exact C-ABI
//! ownership and cancellation contract for the upcoming `SherpaFfiAsrProvider`.

#[path = "alignment.rs"]
pub(crate) mod alignment;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AsrUtterance {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub language: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AsrRequest {
    /// Raw 16kHz 16-bit signed little-endian mono PCM bytes.
    pub pcm: Vec<u8>,
    /// Optional ISO language hint (e.g. "zh", "en").
    pub language: Option<String>,
    /// Per-request deadline enforced by the provider implementation.
    pub timeout: Duration,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AsrError {
    pub code: AsrErrorCode,
    pub message: String,
}

/// Stable error codes shared across Rust providers and future C-ABI wrappers.
#[repr(i32)]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum AsrErrorCode {
    Ok = 0,
    InvalidInput = 1,
    NotLoaded = 2,
    ModelMissing = 3,
    Timeout = 4,
    Cancelled = 5,
    Unavailable = 6,
    InternalError = 7,
}

impl std::fmt::Display for AsrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "asr error ({:?}): {}", self.code, self.message)
    }
}

impl std::error::Error for AsrError {}

/// Cooperative cancellation handle shared between caller and ASR worker thread.
#[derive(Debug, Clone, Default)]
pub struct AsrCancelToken {
    cancelled: Arc<AtomicBool>,
}

impl AsrCancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Abstract ASR backend implemented by mock, local sherpa-onnx FFI, or remote HTTP providers.
pub trait AsrProvider: Send + Sync {
    fn id(&self) -> &'static str;
    /// Whether runtime library & model assets are present (installed/available).
    fn is_available(&self) -> bool {
        true
    }
    /// Disk bytes occupied by model assets (0 if unknown or in-memory).
    fn asset_bytes(&self) -> u64 {
        0
    }
    fn is_loaded(&self) -> bool;
    fn load(&self) -> Result<(), AsrError>;
    fn unload(&self);
    fn transcribe(
        &self,
        req: &AsrRequest,
        cancel: &AsrCancelToken,
    ) -> Result<Vec<AsrUtterance>, AsrError>;
    /// Full text plus optional, complete word alignment from the same inference.
    fn transcribe_aligned(
        &self,
        req: &AsrRequest,
        cancel: &AsrCancelToken,
    ) -> Result<(Vec<AsrUtterance>, Vec<AsrUtterance>), AsrError> {
        self.transcribe(req, cancel).map(|rows| (rows, Vec::new()))
    }
    /// Optional idle unload hook called periodically by the transcription worker.
    fn maybe_unload_idle(&self) -> bool {
        false
    }
}

/// Deterministic in-memory provider used for tests and offline verification.
#[derive(Debug, Default)]
pub struct MockAsrProvider {
    loaded: AtomicBool,
    canned_text: String,
}

impl MockAsrProvider {
    pub fn new(canned_text: impl Into<String>) -> Self {
        Self {
            loaded: AtomicBool::new(false),
            canned_text: canned_text.into(),
        }
    }
}

impl AsrProvider for MockAsrProvider {
    fn id(&self) -> &'static str {
        "asr.mock"
    }

    fn is_loaded(&self) -> bool {
        self.loaded.load(Ordering::SeqCst)
    }

    fn load(&self) -> Result<(), AsrError> {
        self.loaded.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn unload(&self) {
        self.loaded.store(false, Ordering::SeqCst);
    }

    fn transcribe(
        &self,
        req: &AsrRequest,
        cancel: &AsrCancelToken,
    ) -> Result<Vec<AsrUtterance>, AsrError> {
        if cancel.is_cancelled() {
            return Err(AsrError {
                code: AsrErrorCode::Cancelled,
                message: "transcription cancelled before start".to_string(),
            });
        }
        if !self.is_loaded() {
            return Err(AsrError {
                code: AsrErrorCode::NotLoaded,
                message: "mock provider not loaded".to_string(),
            });
        }
        if req.pcm.is_empty() || req.pcm.len() % 2 != 0 {
            return Err(AsrError {
                code: AsrErrorCode::InvalidInput,
                message: "PCM must be non-empty even-length 16kHz 16-bit mono".to_string(),
            });
        }
        let duration_ms = ((req.pcm.len() as u64) * 1000) / 32_000;
        Ok(vec![AsrUtterance {
            start_ms: 0,
            end_ms: duration_ms,
            text: self.canned_text.clone(),
            language: req.language.clone().or_else(|| Some("zh".to_string())),
        }])
    }
}

pub use crate::sherpa::SherpaFfiAsrProvider;

/// Configuration for optional OpenAI-compatible cloud ASR (`/audio/transcriptions`).
/// Sending audio off-device strictly requires explicit `cloud_consent == true`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudAsrConfig {
    pub base_url: String,
    pub model: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub cloud_consent: bool,
}

impl CloudAsrConfig {
    pub fn validate(&self) -> Result<(), AsrError> {
        if !self.cloud_consent {
            return Err(AsrError {
                code: AsrErrorCode::Unavailable,
                message:
                    "cloud_consent_required: 使用云端转写服务前必须明确同意 (cloud_consent: true)"
                        .into(),
            });
        }
        let url = reqwest::Url::parse(self.base_url.trim()).map_err(|_| AsrError {
            code: AsrErrorCode::InvalidInput,
            message: "云端转写服务地址无效".into(),
        })?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(AsrError {
                code: AsrErrorCode::InvalidInput,
                message: "云端转写服务地址必须为无嵌凭据的 http/https URL".into(),
            });
        }
        if self.model.trim().is_empty() {
            return Err(AsrError {
                code: AsrErrorCode::InvalidInput,
                message: "云端转写模型名称不能为空".into(),
            });
        }
        Ok(())
    }
}

fn cloud_base(url: &str) -> &str {
    let base = url.trim().trim_end_matches('/');
    base.strip_suffix("/audio/transcriptions").unwrap_or(base)
}

/// No chat URL rewriting or stored provider credentials for speech discovery.
pub async fn cloud_model_ids(cfg: &CloudAsrConfig) -> Result<Vec<String>, AsrError> {
    cfg.validate()?;
    let failed = || AsrError {
        code: AsrErrorCode::Unavailable,
        message: "无法获取模型列表".into(),
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| failed())?;
    let request = client.get(format!("{}/models", cloud_base(&cfg.base_url)));
    let key = cfg.api_key.trim();
    crate::llm::openai_model_ids(request, (!key.is_empty()).then_some(key))
        .await
        .map_err(|_| failed())
}

/// Optional OpenAI-compatible `/audio/transcriptions` provider (multipart upload).
/// NEVER used as a silent fallback; caller must explicitly request it with `cloud_consent: true`.
pub async fn transcribe_wav_openai_compat(
    cfg: &CloudAsrConfig,
    wav_bytes: &[u8],
    duration_ms: u64,
) -> Result<Vec<AsrUtterance>, AsrError> {
    transcribe_with_tracks(cfg, wav_bytes, duration_ms)
        .await
        .map(|(rows, _)| rows)
}

/// Preserve aligned provider tracks without trusting remote identity names.
pub async fn transcribe_with_tracks(
    cfg: &CloudAsrConfig,
    wav_bytes: &[u8],
    duration_ms: u64,
) -> Result<(Vec<AsrUtterance>, Option<Vec<String>>), AsrError> {
    cfg.validate()?;
    let endpoint = format!("{}/audio/transcriptions", cloud_base(&cfg.base_url));
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| AsrError {
            code: AsrErrorCode::InternalError,
            message: format!("创建云端转写 HTTP 客户端失败: {e}"),
        })?;

    // Construct multipart/form-data body directly (no extra reqwest feature needed).
    let boundary = format!(
        "----MemoBatonBoundary{}",
        crate::store::generate_uuid_v4().replace('-', "")
    );
    let mut body = Vec::with_capacity(wav_bytes.len() + 1024);
    let push_field = |buf: &mut Vec<u8>, name: &str, value: &str| {
        buf.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        buf.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n")
                .as_bytes(),
        );
    };
    push_field(&mut body, "model", cfg.model.trim());
    push_field(&mut body, "response_format", "verbose_json");
    if let Some(lang) = cfg
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        push_field(&mut body, "language", lang);
    }
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n",
    );
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let mut req = client
        .post(&endpoint)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body);
    if !cfg.api_key.trim().is_empty() {
        req = req.bearer_auth(cfg.api_key.trim());
    }
    let resp = req.send().await.map_err(|e| AsrError {
        code: AsrErrorCode::Unavailable,
        message: format!("云端转写请求失败: {e}"),
    })?;
    let status = resp.status();
    let payload: serde_json::Value = resp.json().await.map_err(|e| AsrError {
        code: AsrErrorCode::InternalError,
        message: format!("解析云端转写响应失败: {e}"),
    })?;
    if !status.is_success() || !payload["error"].is_null() {
        // A provider can echo credentials in its error message.
        return Err(AsrError {
            code: AsrErrorCode::Unavailable,
            message: format!("云端转写接口返回错误 (HTTP {status})"),
        });
    }

    let result = parse_transcript(&payload, duration_ms, cfg.language.clone());
    let key = cfg.api_key.trim();
    if !key.is_empty() && result.0.iter().any(|row| {
        row.text.contains(key) || row.language.as_deref().is_some_and(|lang| lang.contains(key))
    }) {
        return Err(AsrError {
            code: AsrErrorCode::Unavailable,
            message: "云端转写结果包含凭据".into(),
        });
    }
    Ok(result)
}

fn parse_transcript(
    payload: &serde_json::Value,
    duration_ms: u64,
    language: Option<String>,
) -> (Vec<AsrUtterance>, Option<Vec<String>>) {
    let lang = payload
        .get("language")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .or(language);
    let full = payload["text"].as_str().unwrap_or("").trim();
    let words = alignment::words(full, lang.clone(), duration_ms, payload);
    if let Some(segs) = payload.get("segments").and_then(|v| v.as_array()) {
        let mut out = Vec::new();
        let mut tracks = std::collections::HashMap::new();
        let mut labels = Vec::new();
        for seg in segs {
            let text = seg
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if text.is_empty() {
                continue;
            }
            let start_ms = seg
                .get("start")
                .and_then(|v| v.as_f64())
                .map(|s| (s.max(0.0) * 1000.0) as u64)
                .unwrap_or(0);
            let end_ms = seg
                .get("end")
                .and_then(|v| v.as_f64())
                .map(|s| (s.max(0.0) * 1000.0) as u64)
                .unwrap_or(duration_ms.max(start_ms));
            if seg["start"].is_number()
                && seg["end"].is_number()
                && end_ms > start_ms
                && end_ms <= duration_ms
            {
                let raw = &seg["speaker"];
                if raw.is_i64() || raw.as_str().is_some_and(|s| !s.trim().is_empty()) {
                    let next = tracks.len() + 1;
                    let number = tracks.entry(raw.to_string()).or_insert(next);
                    labels.push(format!("说话人 {number}"));
                }
            }
            out.push(AsrUtterance {
                start_ms: start_ms.min(duration_ms),
                end_ms: end_ms.max(start_ms).min(duration_ms),
                text: text.to_string(),
                language: lang.clone(),
            });
        }
        if !out.is_empty() {
            let complete = labels.len() == out.len() && tracks.len() > 1;
            let content = |s: &str| {
                s.chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect::<String>()
                    .to_lowercase()
            };
            let entire = full.is_empty()
                || content(full)
                    == content(&out.iter().map(|s| s.text.as_str()).collect::<String>());
            if entire && complete {
                return (out, Some(labels));
            }
            if entire && words.is_none() {
                return (out, None);
            }
        }
    }
    if let Some(rows) = words {
        return (rows, None);
    }
    let text = payload
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        return (Vec::new(), None);
    }
    (
        vec![AsrUtterance {
            start_ms: 0,
            end_ms: duration_ms,
            text,
            language: lang,
        }],
        None,
    )
}

#[cfg(test)]
mod track_tests {
    use super::*;
    #[test]
    fn provider_tracks_are_anonymous_and_require_complete_alignment() {
        let mut payload = serde_json::json!({"segments":[
            {"speaker":"untrusted name","start":0,"end":2,"text":"a"},
            {"speaker":8,"start":2,"end":3,"text":"b"},
            {"speaker":"untrusted name","start":3,"end":4,"text":"c"}
        ]});
        let (_, labels) = parse_transcript(&payload, 4000, None);
        assert_eq!(labels.unwrap(), ["说话人 1", "说话人 2", "说话人 1"]);
        payload["segments"][2]["speaker"] = serde_json::Value::Null;
        let (rows, labels) = parse_transcript(&payload, 4000, None);
        assert_eq!(rows.len(), 3);
        assert!(labels.is_none());
    }
}
