//! Explicit enrollment samples never pass through RecordingQueue or /api/recordings.
use crate::{
    credential_fingerprint, generate_recording_id, normalize_to_pcm16_mono_16k, AudioCaptureSource,
    AudioError, DesktopController, SecretStore, TargetBinding, BYTES_PER_SECOND,
};
use reqwest::RequestBuilder;
use serde::Deserialize;
use std::time::Duration;

pub const MAX_SECONDS: u64 = 25;
const MAX_BYTES: usize = MAX_SECONDS as usize * BYTES_PER_SECOND;
pub const FALLBACK: &str = "以下是录制声纹，不需要保存到记忆。清晨的风吹过街角，路边的小店刚刚开门。我沿着河边慢慢走，看见树影落在水面上。走过那座小桥之后，我停下来听了一会儿鸟叫。";

pub fn level(pcm: &[u8]) -> u8 {
    let peak = pcm
        .chunks_exact(2)
        .map(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs())
        .max()
        .unwrap_or(0);
    (peak as u32 * 100 / 32768) as u8
}

pub struct Sample {
    target: TargetBinding,
    id: String,
    recorded_at: i64,
    pcm: Vec<u8>,
}

pub struct Capture<'a> {
    controller: &'a DesktopController,
    mic: Box<dyn AudioCaptureSource>,
    sample: Option<Sample>,
    resume: bool,
}

impl<'a> Capture<'a> {
    pub fn start(
        controller: &'a DesktopController,
        target: &TargetBinding,
        mut mic: Box<dyn AudioCaptureSource>,
        now: i64,
    ) -> Result<Self, String> {
        if controller.active_target().as_ref() != Some(target) {
            return Err("连接目标已变化".into());
        }
        controller
            .ensure_permission()
            .map_err(|_| "请在系统隐私设置中允许续记访问麦克风")?;
        let resume = controller.is_recording_active();
        if resume {
            controller.interrupt_capture(now).map_err(|e| e.to_string())?;
        }
        controller.set_sampling(true);
        if let Err(e) = mic.start() {
            controller.set_sampling(false);
            let _ = mic.stop();
            if resume {
                controller
                    .start_recording()
                    .map_err(|e| format!("日常录音未恢复：{e}"))?;
            }
            return Err(e.to_string());
        }
        Ok(Self {
            controller,
            mic,
            resume,
            sample: Some(Sample {
                target: target.clone(),
                id: generate_recording_id(),
                recorded_at: now,
                pcm: Vec::new(),
            }),
        })
    }

    pub fn pump(&mut self) -> Result<bool, AudioError> {
        let sample = self.sample.as_mut().unwrap();
        while let Some(frame) = self.mic.next_frame()? {
            let pcm =
                normalize_to_pcm16_mono_16k(&frame.samples, frame.sample_rate, frame.channels)?;
            sample
                .pcm
                .extend_from_slice(&pcm[..pcm.len().min(MAX_BYTES - sample.pcm.len())]);
            if sample.pcm.len() == MAX_BYTES {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn finish(mut self, keep: bool, allow_resume: bool) -> Result<Option<Sample>, String> {
        let before = if keep { self.pump() } else { Ok(false) };
        let stop = self.mic.stop();
        let tail = if keep { self.pump() } else { Ok(false) };
        let sample = self.sample.take().unwrap();
        self.controller.set_sampling(false);
        stop.map_err(|e| e.to_string())?;
        if self.resume
            && allow_resume
            && self.controller.active_target().as_ref() == Some(&sample.target)
        {
            self.controller
                .start_recording()
                .map_err(|e| format!("日常录音未恢复：{e}"))?;
        }
        if !keep {
            return Ok(None);
        }
        before.and(tail).map_err(|e| e.to_string())?;
        if sample.pcm.len() < 3 * BYTES_PER_SECOND {
            return Err("录音太短，请至少朗读 3 秒".into());
        }
        Ok(Some(sample))
    }
}

impl Drop for Capture<'_> {
    fn drop(&mut self) {
        if self.sample.is_some() {
            let _ = self.mic.stop();
            self.controller.set_sampling(false);
        }
    }
}

async fn request(
    target: &TargetBinding,
    secrets: &dyn SecretStore,
    path: &str,
    upload: bool,
) -> Result<RequestBuilder, &'static str> {
    let client = crate::config::http_client_builder_for_url(&target.server_url)
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| "无法连接后端")?;
    let instance = client
        .get(format!("{}/api/instance", target.server_url))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| "后端暂时无法连接")?
        .json::<serde_json::Value>()
        .await
        .map_err(|_| "无法核实后端身份")?;
    if target.instance_id.is_empty()
        || instance["instance_id"].as_str() != Some(&target.instance_id)
    {
        return Err("后端实例不一致，已停止发送");
    }
    let token = secrets
        .get(&target.recording_secret_ref)
        .ok()
        .flatten()
        .filter(|t| !t.is_empty() && credential_fingerprint(t) == target.credential_fingerprint)
        .ok_or("录音授权已变化，请重新连接")?;
    let url = format!("{}/api/recordings/{path}", target.server_url);
    let req = if upload {
        client.post(url).timeout(Duration::from_secs(30))
    } else {
        client.get(url)
    };
    let req = req.header(crate::queue::INSTANCE_HEADER, &target.instance_id);
    if upload && target.managed_local && target.mode == crate::TargetMode::Local
        && crate::is_loopback_url(&target.server_url)
        && target.console_secret_ref.as_deref() == Some("local:console")
    {
        if let Ok(Some(owner)) = secrets.get("local:console") {
            let mut recorder = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| "录音凭据无效")?;
            recorder.set_sensitive(true);
            return Ok(req.bearer_auth(owner)
                .header("x-memobaton-admin", "1")
                .header("x-memobaton-recorder", recorder));
        }
    }
    Ok(req.bearer_auth(token))
}

pub async fn passage(target: &TargetBinding, secrets: &dyn SecretStore) -> String {
    async fn fetch(t: &TargetBinding, s: &dyn SecretStore) -> Option<String> {
        let data = request(t, s, "voice-sample", false)
            .await
            .ok()?
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json::<serde_json::Value>()
            .await
            .ok()?;
        let text = data["sample_text"].as_str()?.trim();
        (!text.is_empty() && text.chars().count() <= 500 && !text.contains('\0'))
            .then(|| text.to_owned())
    }
    tokio::time::timeout(Duration::from_secs(5), fetch(target, secrets))
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| FALLBACK.into())
}

#[derive(Deserialize)]
struct Receipt {
    ok: bool,
    pending_id: String,
    recording_id: String,
    source: String,
    duration_ms: u64,
}

impl Sample {
    pub async fn upload(
        &self,
        current: Option<&TargetBinding>,
        secrets: &dyn SecretStore,
    ) -> Result<String, &'static str> {
        if current != Some(&self.target) {
            return Err("连接目标已变化，样本未发送");
        }
        let res = request(&self.target, secrets, "voice-sample", true)
            .await?
            .header("content-type", "application/octet-stream")
            .header("recording-id", &self.id)
            .header("recorded-at-ms", self.recorded_at.to_string())
            .header(
                "device-now-ms",
                chrono::Utc::now().timestamp_millis().to_string(),
            )
            .body(self.pcm.clone())
            .send()
            .await
            .map_err(|_| "未收到上传回执")?;
        match res.status().as_u16() {
            200 | 201 => {}
            400 => return Err("音频不符合要求，请靠近麦克风重新录制"),
            503 if res.headers().get("x-memobaton-error").is_some_and(|code| code == "recording_paused") =>
                return Err("中心暂停接收，请由所有者在声音设置的高级设置中恢复接收"),
            503 => return Err("中心暂时无法接收声纹"),
            401 | 403 => return Err("设备录音授权不可用"),
            404 | 405 => return Err("当前后端尚未支持独立声纹上传"),
            409 => return Err("实例或样本标识冲突，已停止发送"),
            507 => return Err("后端存储空间不足"),
            _ => return Err("后端未确认接收声纹样本"),
        }
        let receipt = res
            .json::<Receipt>()
            .await
            .map_err(|_| "未收到有效的待确认回执")?;
        if !receipt.ok
            || receipt.pending_id.trim().is_empty()
            || receipt.recording_id != self.id
            || receipt.source.trim().is_empty()
            || receipt.duration_ms.abs_diff((self.pcm.len() / 32) as u64) > 1
        {
            return Err("待确认回执与样本不符");
        }
        Ok(receipt.pending_id)
    }
}

pub async fn connection(target: &TargetBinding, secrets: &dyn SecretStore) -> &'static str {
    let req = match request(target, secrets, "status", false).await {
        Ok(req) => req,
        Err(reason) => return reason,
    };
    match req.send().await {
        Ok(r) if r.status().is_success() => "已连接",
        Ok(r) if matches!(r.status().as_u16(), 401 | 403) => "录音授权已失效",
        Ok(r) if r.status().as_u16() == 503 => "录音接入暂停",
        _ => "连接异常",
    }
}
