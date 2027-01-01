//! `DesktopController`: coordinates independent local Memo Core server and microphone capture
//! across all 4 operating modes, enforces safe target switching, releases mic handles cleanly,
//! and propagates device/power events.

use crate::audio::{
    normalize_to_pcm16_mono_16k, AudioCaptureSource, AudioError, ClipClock, PcmChunker,
};
use crate::config::{DesktopConfig, DesktopMode, TargetBinding, TargetMode, TargetStatus};
use crate::platform::{
    AutostartAdapter, DeviceEvent, DeviceMonitor, MicPermission, PermissionsAdapter, SecretStore,
    TrayAdapter, TrayMenuState,
};
use crate::queue::{QueueError, QueueStatus, RecordingQueue, UploadOutcome};
use crate::server::{LocalServerConfig, LocalServerManager, LocalServerStatus, ServerError};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ControllerError {
    #[error("microphone permission not granted: {0:?}")]
    MicPermissionDenied(MicPermission),
    #[error("no recording target paired")]
    NoActiveTarget,
    #[error("audio error: {0}")]
    Audio(#[from] AudioError),
    #[error("queue error: {0}")]
    Queue(#[from] QueueError),
    #[error("server error: {0}")]
    Server(#[from] ServerError),
    #[error("platform error: {0}")]
    Platform(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingState {
    pub active: bool,
    pub paused: bool,
    pub voice_active: bool,
    pub level: u8,
    #[serde(default)]
    pub captured_ms: u64,
    pub session_id: Option<String>,
    pub target_url: Option<String>,
    pub instance_id: Option<String>,
    pub device_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeModeSummary {
    pub mode: DesktopMode,
    pub local_server_running: bool,
    pub recording_active: bool,
    pub web_window_open: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControllerSnapshot {
    pub mode: RuntimeModeSummary,
    pub local_server: LocalServerStatus,
    pub recording: RecordingState,
    pub active_target: Option<TargetStatus>,
    pub queue: QueueStatus,
    pub autostart_enabled: bool,
}

struct ActiveCapture {
    session_id: String,
    target: TargetBinding,
    chunker: PcmChunker,
    clock: ClipClock,
    device_name: String,
    reopened_at_bytes: Option<u64>,
    pcm_bytes: u64,
}

pub struct DesktopController {
    config: Mutex<DesktopConfig>,
    server: LocalServerManager,
    queue: Arc<RecordingQueue>,
    secrets: Arc<dyn SecretStore>,
    autostart: Arc<dyn AutostartAdapter>,
    tray: Arc<dyn TrayAdapter>,
    devices: Arc<dyn DeviceMonitor>,
    permissions: Arc<dyn PermissionsAdapter>,
    mic: Mutex<Box<dyn AudioCaptureSource>>,
    capture: Mutex<Option<ActiveCapture>>,
    paused: AtomicBool,
    sampling: AtomicBool,
    level: AtomicU8,
    // Serialize the pump with stop, device recovery and target changes.
    lifecycle: Mutex<()>,
    web_window_open: Mutex<bool>,
    session_counter: Mutex<u64>,
}

impl DesktopController {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: DesktopConfig,
        queue: Arc<RecordingQueue>,
        secrets: Arc<dyn SecretStore>,
        autostart: Arc<dyn AutostartAdapter>,
        tray: Arc<dyn TrayAdapter>,
        devices: Arc<dyn DeviceMonitor>,
        permissions: Arc<dyn PermissionsAdapter>,
        mic: Box<dyn AudioCaptureSource>,
    ) -> Self {
        Self {
            config: Mutex::new(config),
            server: LocalServerManager::new(),
            queue,
            secrets,
            autostart,
            tray,
            devices,
            permissions,
            mic: Mutex::new(mic),
            capture: Mutex::new(None),
            paused: AtomicBool::new(false),
            sampling: AtomicBool::new(false),
            level: AtomicU8::new(0),
            lifecycle: Mutex::new(()),
            web_window_open: Mutex::new(false),
            session_counter: Mutex::new(0),
        }
    }

    pub fn set_target(&self, target: TargetBinding) -> Result<Option<String>, ControllerError> {
        // Critical target-switch invariant: finish & flush active recording against ORIGINAL target first!
        let _guard = self.lifecycle.lock().unwrap();
        let flushed_session = self
            .capture
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.session_id.clone());
        self.finish_daily(chrono::Utc::now().timestamp_millis(), true, false)?;
        self.config.lock().unwrap().active_target = Some(target);
        self.sync_tray();
        Ok(flushed_session)
    }

    /// Switch target safely:
    /// 1. Drain and finalize any active recording chunk against the ORIGINAL target.
    /// 2. Bind the new target.
    /// 3. If recording was active, open a fresh session against the NEW target.
    /// Backlogged chunks from the old target stay bound to the old target and are never misdelivered.
    pub fn switch_target(
        &self,
        new_target: TargetBinding,
        now_ms: i64,
    ) -> Result<Option<String>, ControllerError> {
        let _guard = self.lifecycle.lock().unwrap();
        let was_recording = self.is_recording_active();
        self.finish_daily(now_ms, true, false)?;
        self.config.lock().unwrap().active_target = Some(new_target);
        let new_session = if was_recording {
            Some(self.start_daily()?)
        } else {
            None
        };
        self.sync_tray();
        Ok(new_session)
    }

    pub async fn start_local_server(
        &self,
        cfg: LocalServerConfig,
    ) -> Result<LocalServerStatus, ControllerError> {
        let status = self.server.start(cfg).await?;
        self.config.lock().unwrap().local_server_enabled = true;
        self.sync_tray();
        Ok(status)
    }

    /// Stop local server WITHOUT affecting remote recording or queued clips.
    pub fn stop_local_server(&self) -> Result<(), ControllerError> {
        self.server.stop()?;
        self.config.lock().unwrap().local_server_enabled = false;
        self.sync_tray();
        Ok(())
    }

    /// Start microphone capture independently of whether local server is running.
    pub fn start_recording(&self) -> Result<String, ControllerError> {
        let _guard = self.lifecycle.lock().unwrap();
        self.start_daily()
    }

    pub fn ensure_permission(&self) -> Result<(), ControllerError> {
        let mut perm = self
            .permissions
            .microphone_status()
            .map_err(|e| ControllerError::Platform(e.to_string()))?;
        if perm == MicPermission::NotDetermined {
            perm = self
                .permissions
                .request_microphone()
                .map_err(|e| ControllerError::Platform(e.to_string()))?;
        }
        if perm != MicPermission::Granted {
            return Err(ControllerError::MicPermissionDenied(perm));
        }
        Ok(())
    }

    pub fn replace_microphone(
        &self,
        source: Box<dyn AudioCaptureSource>,
    ) -> Result<(), ControllerError> {
        let _guard = self.lifecycle.lock().unwrap();
        if self.is_recording_active() {
            return Err(ControllerError::Platform("请先暂停录音".into()));
        }
        *self.mic.lock().unwrap() = source;
        Ok(())
    }

    pub(crate) fn set_sampling(&self, active: bool) {
        self.sampling.store(active, Ordering::Release);
        self.sync_tray();
    }

    fn start_daily(&self) -> Result<String, ControllerError> {
        if self.sampling.load(Ordering::Acquire) {
            return Err(ControllerError::Platform("请先完成或取消声纹录制".into()));
        }
        if let Some(cap) = self.capture.lock().unwrap().as_ref() {
            return Ok(cap.session_id.clone());
        }
        let (target, chunk_secs) = {
            let cfg = self.config.lock().unwrap();
            let t = cfg
                .active_target
                .clone()
                .ok_or(ControllerError::NoActiveTarget)?;
            (t, cfg.recording.chunk_seconds)
        };
        let chunker = PcmChunker::from_duration_secs(chunk_secs)?;
        self.queue.check_capture_capacity(
            u64::from(chunk_secs) * crate::audio::BYTES_PER_SECOND as u64,
        )?;
        self.ensure_permission()?;
        let mut mic = self.mic.lock().unwrap();
        mic.start()?;
        let device_name = mic.device_name();
        drop(mic);

        let mut counter = self.session_counter.lock().unwrap();
        *counter += 1;
        let session_id = format!(
            "sess-{}-{counter}",
            target.instance_id.chars().take(8).collect::<String>()
        );
        drop(counter);

        self.paused.store(false, Ordering::Relaxed);
        *self.capture.lock().unwrap() = Some(ActiveCapture {
            session_id: session_id.clone(),
            target,
            chunker,
            clock: ClipClock::default_clock(),
            device_name,
            reopened_at_bytes: None,
            pcm_bytes: 0,
        });
        self.config.lock().unwrap().recording_enabled = true;
        self.sync_tray();
        Ok(session_id)
    }

    /// Drain frames currently buffered in the capture source into the persistent queue,
    /// bound to the session's ORIGINAL target (never the current config if switched).
    pub fn pump_capture(&self, now_ms: i64) -> Result<usize, ControllerError> {
        let _guard = self.lifecycle.lock().unwrap();
        let result = match self.drain_frames(now_ms, true) {
            Err(ControllerError::Audio(AudioError::StreamInterrupted(reason))) => {
                {
                    let mut capture = self.capture.lock().unwrap();
                    let cap = capture.as_mut().expect("active while lifecycle locked");
                    // Replenish a single retry after a minute of actual PCM.
                    // A stalled stream cannot refill this budget by waiting.
                    if cap.reopened_at_bytes.is_some_and(|at| {
                        cap.pcm_bytes - at < 60 * crate::audio::BYTES_PER_SECOND as u64
                    }) {
                        return Err(AudioError::StreamInterrupted(format!(
                            "重新打开后仍中断，{reason}"
                        ))
                        .into());
                    }
                    cap.reopened_at_bytes = Some(cap.pcm_bytes);
                }
                tracing::warn!(%reason, "reopening interrupted microphone once");
                self.restart_mic_stream(now_ms)
            }
            other => other,
        };
        if matches!(result, Err(ControllerError::Queue(QueueError::QueueFull))) {
            // Even a caller without a tray must observe that capture has stopped.
            self.paused.store(true, Ordering::Relaxed);
            if let Err(error) = self.finish_daily(now_ms, true, false) {
                tracing::warn!(%error, "could not finalize recording at queue limit");
            }
        }
        result
    }

    fn drain_frames(&self, now_ms: i64, continuing: bool) -> Result<usize, ControllerError> {
        if !self.is_recording_active() {
            return Ok(0);
        }
        let mut peak = 0;
        let mut queued = 0usize;
        loop {
            let frame = {
                let mut mic = self.mic.lock().unwrap();
                mic.next_frame()?
            };
            let Some(frame) = frame else {
                break;
            };
            let pcm =
                normalize_to_pcm16_mono_16k(&frame.samples, frame.sample_rate, frame.channels)?;
            peak = peak.max(crate::voice::level(&pcm));
            let mut cap_guard = self.capture.lock().unwrap();
            let Some(cap) = cap_guard.as_mut() else {
                break;
            };
            cap.pcm_bytes += pcm.len() as u64;
            let ts = cap.clock.sample(frame.captured_at_ms, now_ms);
            let chunks = cap.chunker.push(&pcm, ts)?;
            for chunk in chunks {
                self.queue.enqueue(
                    &cap.target,
                    &cap.session_id,
                    &chunk.recording_id,
                    chunk.started_at_ms,
                    &chunk.pcm,
                    now_ms,
                )?;
                queued += 1;
                // Signal the host's existing pause-and-warn path before collecting
                // another full chunk that could not be journaled.
                if continuing {
                    self.queue.check_capture_capacity(chunk.pcm.len() as u64)?;
                }
            }
        }
        self.level.store(peak, Ordering::Relaxed);
        if queued > 0 {
            self.sync_tray();
        }
        Ok(queued)
    }

    /// Flush partial buffered PCM for the active session against its original target.
    pub fn flush_active_capture_to_queue(&self, now_ms: i64) -> Result<usize, ControllerError> {
        let _guard = self.lifecycle.lock().unwrap();
        self.flush_daily(now_ms, false)
    }

    fn flush_daily(&self, now_ms: i64, manual: bool) -> Result<usize, ControllerError> {
        let mut flushed = self.drain_frames(now_ms, false)?;
        let mut cap_guard = self.capture.lock().unwrap();
        if let Some(cap) = cap_guard.as_mut() {
            // Exactly on a full chunk, journal a control-only request behind
            // the original session's audio. Never manufacture silent PCM.
            let tail = cap.chunker.flush().or_else(|| manual.then(|| crate::audio::PcmChunk {
                recording_id: crate::audio::generate_recording_id(),
                started_at_ms: now_ms,
                pcm: Vec::new(),
            }));
            if let Some(chunk) = tail {
                self.queue.enqueue_clip(
                    &cap.target,
                    &cap.session_id,
                    &chunk.recording_id,
                    chunk.started_at_ms,
                    &chunk.pcm,
                    now_ms,
                    manual,
                )?;
                flushed += usize::from(!chunk.pcm.is_empty());
            }
        }
        Ok(flushed)
    }

    /// Stop microphone capture and release the OS mic handle cleanly.
    /// Does NOT stop the local memory server!
    pub fn stop_recording(&self, now_ms: i64) -> Result<usize, ControllerError> {
        let _guard = self.lifecycle.lock().unwrap();
        self.paused.store(false, Ordering::Relaxed);
        self.finish_daily(now_ms, true, true)
    }

    pub fn pause_recording(&self, now_ms: i64) -> Result<usize, ControllerError> {
        self.pause_capture(now_ms, true)
    }

    pub fn interrupt_capture(&self, now_ms: i64) -> Result<usize, ControllerError> {
        self.pause_capture(now_ms, false)
    }

    fn pause_capture(&self, now_ms: i64, manual: bool) -> Result<usize, ControllerError> {
        let _guard = self.lifecycle.lock().unwrap();
        if self.is_recording_active() {
            self.paused.store(true, Ordering::Relaxed);
        }
        self.finish_daily(now_ms, true, manual)
    }

    pub fn pause_capture_for_shutdown(&self, now_ms: i64) -> Result<usize, ControllerError> {
        let _guard = self.lifecycle.lock().unwrap();
        self.finish_daily(now_ms, false, false)
    }

    fn finish_daily(&self, now_ms: i64, update_config: bool, manual: bool) -> Result<usize, ControllerError> {
        // Even when the disk is full the OS microphone must be released.
        let before = self.drain_frames(now_ms, false);
        let stopped = self.mic.lock().unwrap().stop();
        let tail = self.flush_daily(now_ms, manual);
        self.capture.lock().unwrap().take();
        self.level.store(0, Ordering::Relaxed);
        if update_config {
            self.config.lock().unwrap().recording_enabled = false;
        }
        self.sync_tray();
        stopped?;
        Ok(before? + tail?)
    }

    pub fn active_target(&self) -> Option<TargetBinding> {
        self.config.lock().unwrap().active_target.clone()
    }

    pub fn is_recording_active(&self) -> bool {
        self.capture.lock().unwrap().is_some()
    }

    pub fn is_local_server_running(&self) -> bool {
        self.server.status().running
    }

    /// Closing the web browser window MUST NOT stop recording or the local server.
    pub fn on_web_window_closed(&self) {
        *self.web_window_open.lock().unwrap() = false;
        self.sync_tray();
    }

    pub fn on_web_window_opened(&self) {
        *self.web_window_open.lock().unwrap() = true;
        self.sync_tray();
    }

    /// Handle OS microphone switch and sleep/wake events safely.
    pub fn handle_device_events(&self, now_ms: i64) -> Result<Vec<DeviceEvent>, ControllerError> {
        let _guard = self.lifecycle.lock().unwrap();
        let events = self
            .devices
            .poll_events()
            .map_err(|e| ControllerError::Platform(e.to_string()))?;
        if events.is_empty() || !self.is_recording_active() {
            return Ok(events);
        }
        let follows_default = self.mic.lock().unwrap().follows_default();
        let restart = self.capture.lock().unwrap().as_ref().is_some_and(|cap| {
            events.iter().any(|ev| match ev {
                DeviceEvent::SystemResumed => true,
                DeviceEvent::MicChanged { device_name } => {
                    follows_default && device_name.as_ref() != Some(&cap.device_name)
                }
                DeviceEvent::MicDisconnected { .. } => follows_default,
                DeviceEvent::SystemSleeping => false,
            })
        });
        if restart {
            self.restart_mic_stream(now_ms)?;
        } else if events.contains(&DeviceEvent::SystemSleeping) {
            self.flush_daily(now_ms, false)?;
        }
        self.sync_tray();
        Ok(events)
    }

    fn restart_mic_stream(&self, now_ms: i64) -> Result<usize, ControllerError> {
        self.mic.lock().unwrap().stop()?;
        let flushed = self.flush_daily(now_ms, false)?;
        let mut mic = self.mic.lock().unwrap();
        mic.start()?;
        let opened_name = mic.device_name();
        drop(mic);
        if let Some(cap) = self.capture.lock().unwrap().as_mut() {
            cap.device_name = opened_name;
            cap.clock.reset();
        }
        tracing::info!("audio capture stream restarted");
        Ok(flushed)
    }

    /// Only a saved pairing can authorize background delivery while using the local hub.
    pub fn sync_saved_remote(&self, remote: Option<TargetBinding>) {
        self.config.lock().unwrap().last_remote = remote;
    }

    fn upload_target(cfg: &DesktopConfig, background: bool) -> Option<&TargetBinding> {
        let active = cfg.active_target.as_ref()?;
        if !cfg.recording.auto_upload {
            return None;
        }
        if !background {
            return Some(active);
        }
        let saved = cfg.last_remote.as_ref()?;
        (active.mode == TargetMode::Local
            && saved.mode == TargetMode::Remote
            && !saved.managed_local
            && saved.credential_is_paired()
            && saved.credential_fingerprint != "none")
            .then_some(saved)
    }

    /// One host timer tick. Stopping the microphone does not cancel queued audio.
    pub async fn flush_due_queue(
        &self,
        now_ms: i64,
    ) -> Result<Option<UploadOutcome>, ControllerError> {
        let mut result = None;
        for background in [false, true] {
            let Some(target) = Self::upload_target(&self.config.lock().unwrap(), background).cloned()
            else {
                continue;
            };
            let allowed = || {
                Self::upload_target(&self.config.lock().unwrap(), background) == Some(&target)
            };
            if let Some(out) = self.queue
                .flush_due_for_target(&target, self.secrets.as_ref(), now_ms, allowed)
                .await?
            {
                // Preserve the current binding's status when both partitions ran.
                result.get_or_insert(out);
            }
        }
        if result.is_some() {
            self.sync_tray();
        }
        Ok(result)
    }

    pub async fn flush_queue(&self, now_ms: i64) -> Result<UploadOutcome, ControllerError> {
        let target = self
            .config
            .lock()
            .unwrap()
            .active_target
            .clone()
            .ok_or(ControllerError::NoActiveTarget)?;
        let out = self
            .queue
            .flush_for_target(&target, self.secrets.as_ref(), now_ms)
            .await?;
        self.sync_tray();
        Ok(out)
    }

    pub fn snapshot(&self) -> Result<ControllerSnapshot, ControllerError> {
        let server_status = self.server.status();
        let cfg = self.config.lock().unwrap();
        let cap = self.capture.lock().unwrap();
        let rec_active = cap.is_some();
        let web_open = *self.web_window_open.lock().unwrap();
        let mode = match (server_status.running, rec_active) {
            (true, false) => DesktopMode::LocalServerOnly,
            (false, true) => DesktopMode::RemoteRecordingOnly,
            (true, true) => DesktopMode::LocalServerAndRecording,
            (false, false) => DesktopMode::BrowseOnly,
        };
        let queue_status = self.queue.status_for_target(cfg.active_target.as_ref())?;
        let autostart_enabled = self.autostart.is_enabled().unwrap_or(cfg.autostart_enabled);
        Ok(ControllerSnapshot {
            mode: RuntimeModeSummary {
                mode,
                local_server_running: server_status.running,
                recording_active: rec_active,
                web_window_open: web_open,
            },
            local_server: server_status,
            recording: RecordingState {
                active: rec_active,
                captured_ms: cap.as_ref().map_or(0, |c| {
                    c.pcm_bytes * 1000 / crate::audio::BYTES_PER_SECOND as u64
                }),
                paused: self.paused.load(Ordering::Relaxed),
                voice_active: self.sampling.load(Ordering::Acquire),
                level: self.level.load(Ordering::Relaxed),
                session_id: cap.as_ref().map(|c| c.session_id.clone()),
                target_url: cap.as_ref().map(|c| c.target.server_url.clone()),
                instance_id: cap.as_ref().map(|c| c.target.instance_id.clone()),
                device_name: cap.as_ref().map(|c| c.device_name.clone()),
            },
            active_target: cfg.active_target.as_ref().map(TargetStatus::from),
            queue: queue_status,
            autostart_enabled,
        })
    }

    pub fn sync_tray(&self) {
        if let Ok(snap) = self.snapshot() {
            let target_summary = snap
                .active_target
                .as_ref()
                .map(|t| t.server_url.clone())
                .unwrap_or_else(|| "unpaired".into());
            let paused_reason = snap.queue.paused_reason.as_ref().map(|r| format!("{r:?}"));
            let tooltip = format!(
                "MemoBaton | server:{} | rec:{} | pending: {} current / {} total",
                if snap.mode.local_server_running {
                    "on"
                } else {
                    "off"
                },
                if snap.recording.voice_active {
                    "voice sample"
                } else if snap.mode.recording_active {
                    "on"
                } else {
                    "off"
                },
                snap.queue.current_outstanding,
                snap.queue.total_outstanding
            );
            let _ = self.tray.update(&TrayMenuState {
                local_server_running: snap.mode.local_server_running,
                recording_active: snap.mode.recording_active,
                recording_paused: snap.recording.paused,
                voice_active: snap.recording.voice_active,
                autostart: snap.autostart_enabled,
                pending_uploads: snap.queue.current_outstanding,
                total_uploads: snap.queue.total_outstanding,
                paused_reason,
                target_summary,
                tooltip,
            });
        }
    }
}
