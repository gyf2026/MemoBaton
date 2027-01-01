use crate::{
    now_ms,
    platform::{
        default_capture_source,
        dialog::ask,
    },
};
use memobaton_desktop_core::{
    voice::{passage, Capture, MAX_SECONDS},
    DesktopController, SecretStore,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;
use tokio::time::{interval, sleep, Duration};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelVoiceState {
    pub active: bool,
    pub elapsed_ms: u64,
    pub max_ms: u64,
    pub level: u8,
    pub passage: String,
    pub status: String,
    pub message: Option<String>,
}

impl Default for PanelVoiceState {
    fn default() -> Self {
        Self {
            active: false,
            elapsed_ms: 0,
            max_ms: MAX_SECONDS * 1000,
            level: 0,
            passage: String::new(),
            status: "idle".to_string(),
            message: None,
        }
    }
}

#[derive(Default)]
pub struct PanelVoiceManager {
    state: Arc<Mutex<PanelVoiceState>>,
    stop_tx: Mutex<Option<oneshot::Sender<bool>>>,
}

impl PanelVoiceManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn status(&self) -> PanelVoiceState {
        self.state.lock().unwrap().clone()
    }

    pub fn finish(&self, cancel: bool) -> bool {
        if let Some(tx) = self.stop_tx.lock().unwrap().take() {
            let _ = tx.send(cancel);
            true
        } else {
            false
        }
    }

    pub async fn start(
        self: &Arc<Self>,
        controller: Arc<DesktopController>,
        secrets: Arc<dyn SecretStore>,
        preferred: Option<String>,
    ) -> Result<PanelVoiceState, String> {
        {
            let st = self.state.lock().unwrap();
            if st.active || st.status == "uploading" {
                return Err("声纹正在录制或上传中".into());
            }
        }
        let target = controller.active_target().ok_or("请先连接记忆中心")?;
        let text = passage(&target, secrets.as_ref()).await;
        let (stop_tx, stop_rx) = oneshot::channel::<bool>();
        {
            *self.stop_tx.lock().unwrap() = Some(stop_tx);
            let mut st = self.state.lock().unwrap();
            *st = PanelVoiceState {
                active: true,
                elapsed_ms: 0,
                max_ms: MAX_SECONDS * 1000,
                level: 0,
                passage: text.clone(),
                status: "recording".to_string(),
                message: None,
            };
        }

        let state_ref = Arc::clone(&self.state);
        let mgr_ref = Arc::clone(self);
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let mut capture = match Capture::start(
                &controller,
                &target,
                default_capture_source(preferred),
                now_ms(),
            ) {
                Ok(c) => c,
                Err(e) => {
                    mgr_ref.stop_tx.lock().unwrap().take();
                    let mut st = state_ref.lock().unwrap();
                    st.active = false;
                    st.status = "error".into();
                    st.message = Some(e);
                    return;
                }
            };

            let cancel = {
                let deadline = sleep(Duration::from_secs(MAX_SECONDS));
                tokio::pin!(stop_rx, deadline);
                let mut tick = interval(Duration::from_millis(60));
                loop {
                    tokio::select! {
                        biased;
                        res = &mut stop_rx => break res.unwrap_or(true),
                        _ = &mut deadline => break false,
                        _ = tick.tick() => {
                            let elapsed = started.elapsed().as_millis() as u64;
                            match capture.pump() {
                                Ok(false) => {
                                    let mut st = state_ref.lock().unwrap();
                                    st.elapsed_ms = elapsed.min(MAX_SECONDS * 1000);
                                    st.level = controller.snapshot().map(|s| s.recording.level).unwrap_or(0);
                                }
                                Ok(true) => break false,
                                Err(e) => {
                                    let _ = capture.finish(false, true);
                                    mgr_ref.stop_tx.lock().unwrap().take();
                                    let mut st = state_ref.lock().unwrap();
                                    st.active = false;
                                    st.status = "error".into();
                                    st.message = Some(e.to_string());
                                    return;
                                }
                            }
                        }
                    }
                }
            };

            mgr_ref.stop_tx.lock().unwrap().take();
            if cancel {
                let _ = capture.finish(false, true);
                let mut st = state_ref.lock().unwrap();
                *st = PanelVoiceState::default();
                return;
            }

            let sample = match capture.finish(true, true) {
                Ok(Some(s)) => s,
                Ok(None) => {
                    let mut st = state_ref.lock().unwrap();
                    *st = PanelVoiceState::default();
                    return;
                }
                Err(e) => {
                    let mut st = state_ref.lock().unwrap();
                    st.active = false;
                    st.status = "error".into();
                    st.message = Some(e);
                    return;
                }
            };

            {
                let mut st = state_ref.lock().unwrap();
                st.active = false;
                st.status = "uploading".into();
                st.message = Some("正在上传声纹样本…".into());
            }

            match sample
                .upload(controller.active_target().as_ref(), secrets.as_ref())
                .await
            {
                Ok(receipt) => {
                    let local = target.managed_local && controller.is_local_server_running();
                    if controller.active_target().as_ref() == Some(&target) {
                        let launch = crate::build_console_open_url(
                            &target.server_url,
                            Some(&target),
                            secrets.as_ref(),
                            local,
                        )
                        .await;
                        if let Ok(mut url) = url::Url::parse(&launch) {
                            let fragment = url::form_urlencoded::Serializer::new(String::new())
                                .append_pair("sample", &receipt)
                                .append_pair("instance", &target.instance_id)
                                .finish();
                            let hash = match url.fragment() {
                                Some(ticket) => format!("{ticket}&{fragment}"),
                                None => fragment,
                            };
                            url.set_fragment(Some(&hash));
                            let _ = crate::platform::open_in_browser(url.as_str());
                        }
                    }
                    let mut st = state_ref.lock().unwrap();
                    st.active = false;
                    st.status = "done".into();
                    st.message = Some("声纹已上传，请在浏览器确认归属".into());
                }
                Err(reason) => {
                    let mut st = state_ref.lock().unwrap();
                    st.active = false;
                    st.status = "error".into();
                    st.message = Some(reason.to_string());
                }
            }
        });

        Ok(self.status())
    }
}

pub async fn record(
    controller: &DesktopController,
    secrets: &dyn SecretStore,
    preferred: Option<String>,
) -> Result<(), String> {
    let target = controller.active_target().ok_or("请先连接后端")?;
    let text = passage(&target, secrets).await;
    let preview=format!("录制声纹 · {}\n\n{text}\n\n请自然朗读 3 至 25 秒。满 25 秒自动发送，发送后可在网页确认归属。日常录音会暂停，结束后恢复。",target.server_url);
    'record: loop {
        if ask(&preview, &["取消", "开始录制"], "buttons").await != "开始录制" {
            return Ok(());
        }
        let mut capture = Capture::start(
            controller,
            &target,
            default_capture_source(preferred.clone()),
            now_ms(),
        )?;
        let prompt =
            format!("● 正在录制声纹 · 25 秒后自动发送\n\n{text}\n\n读完后点「完成并发送」。");
        let choice = {
            let answer = ask(&prompt, &["取消", "重新录制", "完成并发送"], "buttons");
            let deadline = sleep(Duration::from_secs(MAX_SECONDS));
            tokio::pin!(answer, deadline);
            let mut tick = interval(Duration::from_millis(60));
            loop {
                tokio::select! {
                    biased;
                    answer=&mut answer=>break answer,
                    _=&mut deadline=>break "完成并发送".to_string(),
                    _=tick.tick()=>match capture.pump(){
                        Ok(false)=>{},
                        Ok(true)=>break "完成并发送".to_string(),
                        Err(e)=>{capture.finish(false,true)?;return Err(e.to_string());}
                    }
                }
            }
        };
        let sample = match capture.finish(choice == "完成并发送", true) {
            Ok(Some(sample)) => sample,
            Ok(None) if choice == "重新录制" => continue,
            Ok(None) => return Ok(()),
            Err(e) => {
                if ask(&e, &["取消", "重新录制"], "buttons").await == "重新录制" {
                    continue;
                }
                return Ok(());
            }
        };
        loop {
            match sample
                .upload(controller.active_target().as_ref(), secrets)
                .await
            {
                Ok(receipt) => {
                    if controller.active_target().as_ref() != Some(&target) {
                        return Err("连接已变化，请在原中心确认声纹。".into());
                    }
                    let local = target.managed_local && controller.is_local_server_running();
                    if !local && ask("声纹已提交。请使用中心所有者身份在网页确认归属。",
                        &["稍后确认", "打开网页"], "buttons").await != "打开网页" {
                        return Ok(());
                    }
                    let launch = crate::build_console_open_url(&target.server_url, Some(&target), secrets, local).await;
                    let mut url = url::Url::parse(&launch).map_err(|_| "中心地址无效")?;
                    let fragment = url::form_urlencoded::Serializer::new(String::new())
                        .append_pair("sample", &receipt)
                        .append_pair("instance", &target.instance_id)
                        .finish();
                    let hash = match url.fragment() {
                        Some(ticket) => format!("{ticket}&{fragment}"),
                        None => fragment,
                    };
                    url.set_fragment(Some(&hash));
                    if controller.active_target().as_ref() != Some(&target) {
                        return Err("连接已变化，请在原中心确认声纹。".into());
                    }
                    crate::platform::open_in_browser(url.as_str())?;
                    return Ok(());
                }
                Err(reason) => {
                    let msg = format!("{reason}。可重试同一份样本，取消会清除本机副本。");
                    match ask(&msg, &["取消", "重新录制", "重试上传"], "buttons")
                        .await
                        .as_str()
                    {
                        "重新录制" => continue 'record,
                        "重试上传" => continue,
                        _ => return Ok(()),
                    }
                }
            }
        }
    }
}
