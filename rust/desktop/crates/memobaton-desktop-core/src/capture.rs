//! Cross-platform OS microphone capture powered by `cpal` (CoreAudio on macOS, WASAPI on Windows).
//!
//! Design:
//! - A dedicated worker thread owns the `cpal::Stream`, keeping `!Send` backend streams safe
//!   across macOS/Windows and isolating real-time callbacks from async locks.
//! - Calling `stop()` synchronously commands the worker thread to drop the `cpal::Stream` before
//!   returning, guaranteeing immediate release of the OS microphone handle.
//! - Captured buffers (`f32`, `i16`, `u16`, `i32`, `f64`) are normalized to `f32` `CapturedFrame`s
//!   and pushed into a bounded `FrameQueue` (drop-oldest on overflow to prevent OOM).

use crate::audio::{AudioCaptureSource, AudioError, CapturedFrame};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const DEFAULT_MAX_QUEUED_FRAMES: usize = 512;

/// Convert interleaved `i16` samples into normalized `f32` in `[-1.0, 1.0]`.
pub fn i16_samples_to_f32(samples: &[i16]) -> Vec<f32> {
    samples
        .iter()
        .map(|&s| {
            if s < 0 {
                s as f32 / 32_768.0
            } else {
                s as f32 / 32_767.0
            }
        })
        .collect()
}

/// Convert interleaved `u16` samples (origin 32768) into normalized `f32` in `[-1.0, 1.0]`.
pub fn u16_samples_to_f32(samples: &[u16]) -> Vec<f32> {
    samples
        .iter()
        .map(|&s| ((s as f32 - 32_768.0) / 32_768.0).clamp(-1.0, 1.0))
        .collect()
}

/// Convert interleaved `i32` samples into normalized `f32` in `[-1.0, 1.0]`.
pub fn i32_samples_to_f32(samples: &[i32]) -> Vec<f32> {
    samples
        .iter()
        .map(|&s| (s as f64 / 2_147_483_648.0).clamp(-1.0, 1.0) as f32)
        .collect()
}

/// Convert interleaved `f64` samples into clamped `f32` in `[-1.0, 1.0]`.
pub fn f64_samples_to_f32(samples: &[f64]) -> Vec<f32> {
    samples
        .iter()
        .map(|&s| {
            if s.is_finite() {
                (s as f32).clamp(-1.0, 1.0)
            } else {
                0.0
            }
        })
        .collect()
}

/// Bounded ring queue of captured audio frames. Drops oldest frame on overflow so a stalled
/// consumer cannot exhaust memory.
#[derive(Clone)]
pub struct FrameQueue {
    inner: Arc<Mutex<VecDeque<CapturedFrame>>>,
    max_frames: usize,
    dropped: Arc<AtomicU64>,
    xruns: Arc<AtomicU64>,
}

impl FrameQueue {
    pub fn new(max_frames: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(max_frames.min(64)))),
            max_frames: max_frames.max(1),
            xruns: Arc::default(),
            dropped: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn push(&self, frame: CapturedFrame) {
        if frame.samples.is_empty() {
            return;
        }
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        while q.len() >= self.max_frames {
            q.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        q.push_back(frame);
    }

    pub fn pop(&self) -> Option<CapturedFrame> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Stats tracking open/close lifecycle of capture streams.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CaptureStats {
    pub open_count: usize,
    pub close_count: usize,
    pub stream_held: bool,
    pub dropped_frames: u64,
}

enum WorkerCmd {
    Start {
        reply: SyncSender<Result<String, AudioError>>,
    },
    Stop {
        reply: SyncSender<()>,
    },
    Shutdown,
}

/// Real cross-platform microphone capture source backed by `cpal`.
///
/// Guarantees that `stop()` waits until the underlying `cpal::Stream` is completely dropped
/// on the worker thread so the OS microphone indicator turns off immediately.
pub struct CpalCaptureSource {
    preferred_device: Option<String>,
    device_name: Arc<Mutex<String>>,
    frames: FrameQueue,
    last_frame: Instant,
    active: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<AudioError>>>,
    open_count: Arc<AtomicUsize>,
    close_count: Arc<AtomicUsize>,
    stream_held: Arc<AtomicBool>,
    cmd_tx: Option<SyncSender<WorkerCmd>>,
    worker: Option<JoinHandle<()>>,
}

impl Default for CpalCaptureSource {
    fn default() -> Self {
        Self::new(None)
    }
}

impl CpalCaptureSource {
    pub fn new(preferred_device: Option<String>) -> Self {
        let initial_name = preferred_device
            .clone()
            .unwrap_or_else(|| "default-input".to_string());
        Self::with_factory(
            preferred_device,
            initial_name,
            DEFAULT_MAX_QUEUED_FRAMES,
            open_cpal_stream,
        )
    }

    /// Construct a capture source with a custom stream factory (used by unit tests to verify
    /// synchronous stream drop/release semantics without physical audio hardware).
    pub fn with_factory<F, S>(
        preferred_device: Option<String>,
        initial_name: String,
        max_frames: usize,
        factory: F,
    ) -> Self
    where
        F: Fn(
                Option<&str>,
                FrameQueue,
                Arc<Mutex<Option<AudioError>>>,
            ) -> Result<(String, S), AudioError>
            + Send
            + 'static,
        S: 'static,
    {
        let device_name = Arc::new(Mutex::new(initial_name));
        let frames = FrameQueue::new(max_frames);
        let active = Arc::new(AtomicBool::new(false));
        let last_error = Arc::new(Mutex::new(None));
        let open_count = Arc::new(AtomicUsize::new(0));
        let close_count = Arc::new(AtomicUsize::new(0));
        let stream_held = Arc::new(AtomicBool::new(false));

        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<WorkerCmd>(8);
        let w_pref = preferred_device.clone();
        let w_device_name = device_name.clone();
        let w_frames = frames.clone();
        let w_active = active.clone();
        let w_last_error = last_error.clone();
        let w_open = open_count.clone();
        let w_close = close_count.clone();
        let w_held = stream_held.clone();

        let worker = thread::Builder::new()
            .name("memobaton-audio-capture".into())
            .spawn(move || {
                let mut current_stream: Option<S> = None;
                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        WorkerCmd::Start { reply } => {
                            if current_stream.take().is_some() {
                                w_held.store(false, Ordering::SeqCst);
                                w_close.fetch_add(1, Ordering::SeqCst);
                            }
                            *w_last_error.lock().unwrap() = None;
                            match factory(w_pref.as_deref(), w_frames.clone(), w_last_error.clone())
                            {
                                Ok((name, stream)) => {
                                    *w_device_name.lock().unwrap() = name.clone();
                                    current_stream = Some(stream);
                                    w_open.fetch_add(1, Ordering::SeqCst);
                                    w_held.store(true, Ordering::SeqCst);
                                    w_active.store(true, Ordering::SeqCst);
                                    let _ = reply.send(Ok(name));
                                }
                                Err(err) => {
                                    *w_last_error.lock().unwrap() = Some(err.clone());
                                    w_active.store(false, Ordering::SeqCst);
                                    w_held.store(false, Ordering::SeqCst);
                                    let _ = reply.send(Err(err));
                                }
                            }
                        }
                        WorkerCmd::Stop { reply } => {
                            let dropped = current_stream.take().is_some();
                            // Stream is now dropped synchronously on this thread, releasing the OS mic.
                            w_active.store(false, Ordering::SeqCst);
                            w_held.store(false, Ordering::SeqCst);
                            if dropped {
                                w_close.fetch_add(1, Ordering::SeqCst);
                            }
                            let _ = reply.send(());
                        }
                        WorkerCmd::Shutdown => {
                            let dropped = current_stream.take().is_some();
                            w_active.store(false, Ordering::SeqCst);
                            w_held.store(false, Ordering::SeqCst);
                            if dropped {
                                w_close.fetch_add(1, Ordering::SeqCst);
                            }
                            break;
                        }
                    }
                }
            })
            .expect("failed to spawn audio capture worker thread");

        Self {
            preferred_device,
            device_name,
            frames,
            last_frame: Instant::now(),
            active,
            last_error,
            open_count,
            close_count,
            stream_held,
            cmd_tx: Some(cmd_tx),
            worker: Some(worker),
        }
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap()
            .as_ref()
            .map(ToString::to_string)
    }

    pub fn dropped_frames(&self) -> u64 {
        self.frames.dropped_frames()
    }

    pub fn stats(&self) -> CaptureStats {
        CaptureStats {
            open_count: self.open_count.load(Ordering::SeqCst),
            close_count: self.close_count.load(Ordering::SeqCst),
            stream_held: self.stream_held.load(Ordering::SeqCst),
            dropped_frames: self.frames.dropped_frames(),
        }
    }

    pub fn preferred_device(&self) -> Option<&str> {
        self.preferred_device.as_deref()
    }

    /// Enumerate available input device names via `cpal`.
    pub fn list_input_devices() -> Result<Vec<String>, AudioError> {
        let host = cpal::default_host();
        let devices = host
            .input_devices()
            .map_err(|e| AudioError::CaptureFailed(format!("failed listing input devices: {e}")))?;
        let mut names = Vec::new();
        for d in devices {
            if let Ok(desc) = d.description() {
                names.push(desc.name().to_string());
            } else {
                names.push(d.to_string());
            }
        }
        Ok(names)
    }

    /// Query the OS default input device name via `cpal`.
    pub fn default_input_device_name() -> Option<String> {
        let host = cpal::default_host();
        let dev = host.default_input_device()?;
        dev.description()
            .map(|d| d.name().to_string())
            .ok()
            .or_else(|| Some(dev.to_string()))
    }
}

impl AudioCaptureSource for CpalCaptureSource {
    fn follows_default(&self) -> bool {
        self.preferred_device.is_none()
    }

    fn device_name(&self) -> String {
        self.device_name.lock().unwrap().clone()
    }

    fn start(&mut self) -> Result<(), AudioError> {
        self.frames.clear();
        let tx = self
            .cmd_tx
            .as_ref()
            .ok_or_else(|| AudioError::CaptureFailed("capture worker stopped".into()))?;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        tx.send(WorkerCmd::Start { reply: reply_tx })
            .map_err(|_| AudioError::CaptureFailed("capture worker unavailable".into()))?;
        let name = reply_rx
            .recv()
            .map_err(|_| AudioError::CaptureFailed("capture worker dropped reply".into()))??;
        self.last_frame = Instant::now();
        tracing::info!(device = %name, "audio capture stream started");
        Ok(())
    }

    fn next_frame(&mut self) -> Result<Option<CapturedFrame>, AudioError> {
        if let Some(frame) = self.frames.pop() {
            self.last_frame = Instant::now();
            let gaps = self.frames.xruns.swap(0, Ordering::Relaxed);
            if gaps > 0 {
                tracing::warn!(gaps, "audio discontinuity, input frames available");
            }
            return Ok(Some(frame));
        }
        if self.is_active() {
            if let Some(err) = self.last_error.lock().unwrap().take() {
                return Err(err);
            }
            if self.last_frame.elapsed() >= Duration::from_secs(3) {
                return Err(AudioError::StreamInterrupted(
                    "连续 3 秒未收到音频帧".into(),
                ));
            }
        }
        Ok(None)
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        if let Some(tx) = self.cmd_tx.as_ref() {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx.send(WorkerCmd::Stop { reply: reply_tx }).is_ok() {
                let _ = reply_rx.recv();
            }
        }
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
}

impl Drop for CpalCaptureSource {
    fn drop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(WorkerCmd::Shutdown);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn select_input_device(
    host: &cpal::Host,
    preferred: Option<&str>,
) -> Result<(cpal::Device, String), AudioError> {
    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(devices) = host.input_devices() {
            for dev in devices {
                let name = dev
                    .description()
                    .map(|d| d.name().to_string())
                    .unwrap_or_else(|_| dev.to_string());
                if name.eq_ignore_ascii_case(pref) {
                    return Ok((dev, name));
                }
            }
        }
        return Err(AudioError::CaptureFailed(format!(
            "所选麦克风不可用，请重新选择：{pref}"
        )));
    }
    let dev = host
        .default_input_device()
        .ok_or_else(|| AudioError::CaptureFailed("no default audio input device found".into()))?;
    let name = dev
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| dev.to_string());
    Ok((dev, name))
}

fn open_cpal_stream(
    preferred: Option<&str>,
    frames: FrameQueue,
    last_error: Arc<Mutex<Option<AudioError>>>,
) -> Result<(String, cpal::Stream), AudioError> {
    let host = cpal::default_host();
    let (device, name) = select_input_device(&host, preferred)?;
    let supported = device.default_input_config().map_err(|e| {
        AudioError::CaptureFailed(format!(
            "failed querying default input config for '{name}': {e}"
        ))
    })?;
    let sample_format = supported.sample_format();
    let stream_cfg: StreamConfig = supported.into();
    let sample_rate = stream_cfg.sample_rate;
    let channels = stream_cfg.channels;

    tracing::info!(device = %name, ?sample_format, sample_rate, channels, buffer = ?stream_cfg.buffer_size, "native microphone format");
    let xruns = frames.xruns.clone();
    let err_cb = move |err| report_input_error(err, &xruns, &last_error);

    let stream = match sample_format {
        SampleFormat::F32 => {
            let q = frames;
            device.build_input_stream(
                stream_cfg,
                move |data: &[f32], _| {
                    q.push(CapturedFrame {
                        samples: data.to_vec(),
                        sample_rate,
                        channels,
                        captured_at_ms: now_ms(),
                    });
                },
                err_cb,
                None,
            )
        }
        SampleFormat::I16 => {
            let q = frames;
            device.build_input_stream(
                stream_cfg,
                move |data: &[i16], _| {
                    q.push(CapturedFrame {
                        samples: i16_samples_to_f32(data),
                        sample_rate,
                        channels,
                        captured_at_ms: now_ms(),
                    });
                },
                err_cb,
                None,
            )
        }
        SampleFormat::U16 => {
            let q = frames;
            device.build_input_stream(
                stream_cfg,
                move |data: &[u16], _| {
                    q.push(CapturedFrame {
                        samples: u16_samples_to_f32(data),
                        sample_rate,
                        channels,
                        captured_at_ms: now_ms(),
                    });
                },
                err_cb,
                None,
            )
        }
        SampleFormat::I32 => {
            let q = frames;
            device.build_input_stream(
                stream_cfg,
                move |data: &[i32], _| {
                    q.push(CapturedFrame {
                        samples: i32_samples_to_f32(data),
                        sample_rate,
                        channels,
                        captured_at_ms: now_ms(),
                    });
                },
                err_cb,
                None,
            )
        }
        SampleFormat::F64 => {
            let q = frames;
            device.build_input_stream(
                stream_cfg,
                move |data: &[f64], _| {
                    q.push(CapturedFrame {
                        samples: f64_samples_to_f32(data),
                        sample_rate,
                        channels,
                        captured_at_ms: now_ms(),
                    });
                },
                err_cb,
                None,
            )
        }
        other => {
            return Err(AudioError::CaptureFailed(format!(
                "unsupported input sample format {other:?} on device '{name}'"
            )));
        }
    }
    .map_err(|e| {
        AudioError::CaptureFailed(format!("failed opening input stream on '{name}': {e}"))
    })?;

    stream.play().map_err(|e| {
        AudioError::CaptureFailed(format!("failed starting input stream on '{name}': {e}"))
    })?;

    Ok((name, stream))
}

// WASAPI reports DATA_DISCONTINUITY before delivering the current packet.
// Do not log, reopen or discard that packet on the realtime thread.
fn report_input_error(err: cpal::Error, xruns: &AtomicU64, slot: &Mutex<Option<AudioError>>) {
    use cpal::ErrorKind::*;
    let failure = match err.kind() {
        Xrun => {
            xruns.fetch_add(1, Ordering::Relaxed);
            return;
        }
        DeviceChanged | RealtimeDenied => return,
        StreamInvalidated | DeviceNotAvailable => AudioError::StreamInterrupted(err.to_string()),
        _ => AudioError::CaptureFailed(err.to_string()),
    };
    let mut pending = slot.lock().unwrap_or_else(|e| e.into_inner());
    if !matches!(*pending, Some(AudioError::CaptureFailed(_))) {
        *pending = Some(failure);
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;

    #[test]
    fn discontinuity_keeps_packet_but_no_frames_triggers_watchdog() {
        let mut mic = CpalCaptureSource::with_factory(None, "test".into(), 4, |_, q, slot| {
            report_input_error(cpal::ErrorKind::Xrun.into(), &q.xruns, &slot);
            q.push(CapturedFrame {
                samples: vec![0.0; 160],
                sample_rate: 16000,
                channels: 1,
                captured_at_ms: 1,
            });
            Ok(("test".into(), ()))
        });
        mic.start().unwrap();
        assert_eq!(mic.next_frame().unwrap().unwrap().samples.len(), 160);
        assert!(mic.next_frame().unwrap().is_none());
        mic.last_frame -= Duration::from_secs(4);
        assert!(matches!(
            mic.next_frame(),
            Err(AudioError::StreamInterrupted(_))
        ));
        mic.stop().unwrap();
        assert!(mic.next_frame().unwrap().is_none());
    }

    #[test]
    fn repeated_wasapi_discontinuities_across_start_pause_and_resume() {
        let mut mic = CpalCaptureSource::with_factory(None, "test".into(), 4, |_, q, slot| {
            for packet in 0..4 {
                report_input_error(cpal::ErrorKind::Xrun.into(), &q.xruns, &slot);
                q.push(CapturedFrame {
                    samples: vec![0.1; 160],
                    sample_rate: 16000,
                    channels: 1,
                    captured_at_ms: packet * 10,
                });
            }
            Ok(("test".into(), ()))
        });
        for _ in 0..4 {
            mic.start().unwrap();
            for packet in 0..4 {
                assert_eq!(
                    mic.next_frame().unwrap().unwrap().captured_at_ms,
                    packet * 10
                );
            }
            assert!(mic.next_frame().unwrap().is_none());
            assert!(mic.is_active());
            mic.stop().unwrap();
        }
        assert_eq!(mic.stats().close_count, 4);
        assert_eq!(mic.stats().dropped_frames, 0);
    }

    #[test]
    fn recoverable_notifications_cannot_mask_a_fatal_error() {
        let slot = Mutex::new(None);
        let gaps = AtomicU64::default();
        use cpal::ErrorKind::*;
        for kind in [PermissionDenied, Xrun, DeviceChanged, StreamInvalidated] {
            report_input_error(kind.into(), &gaps, &slot);
        }
        assert_eq!(gaps.load(Ordering::Relaxed), 1);
        assert!(matches!(
            slot.into_inner().unwrap(),
            Some(AudioError::CaptureFailed(_))
        ));
    }
}
