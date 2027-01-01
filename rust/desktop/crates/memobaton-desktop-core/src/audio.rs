//! Audio capture trait, PCM normalization (`16kHz / 16-bit LE / mono`), WAV codec,
//! chunking, and monotonic clip clock (ported from `desktop/src/pcm.js` & `clip-time.js`).

use std::sync::{Arc, Mutex};
use thiserror::Error;

pub const SAMPLE_RATE: u32 = 16_000;
pub const SAMPLE_WIDTH: usize = 2;
pub const CHANNELS: u16 = 1;
pub const BYTES_PER_SECOND: usize = SAMPLE_RATE as usize * SAMPLE_WIDTH * CHANNELS as usize;
pub const MAX_CLIP_DURATION_SECS: u32 = 60;
pub const MAX_CLIP_BYTES: usize = BYTES_PER_SECOND * MAX_CLIP_DURATION_SECS as usize; // 1_920_000 bytes

#[derive(Debug, Clone, Error)]
pub enum AudioError {
    #[error("invalid sample rate: {0}")]
    InvalidSampleRate(u32),
    #[error("invalid channel count: {0}")]
    InvalidChannels(u16),
    #[error("invalid PCM payload: {0}")]
    InvalidPcm(String),
    #[error("invalid WAV payload: {0}")]
    InvalidWav(String),
    #[error("capture device error: {0}")]
    CaptureFailed(String),
    #[error("麦克风数据中断：{0}")]
    StreamInterrupted(String),
}

pub fn duration_secs(pcm_bytes: usize) -> f64 {
    pcm_bytes as f64 / BYTES_PER_SECOND as f64
}

/// Generate a random 24-character lowercase hex recording ID (`^[a-f0-9]{24}$`).
pub fn generate_recording_id() -> String {
    let mut bytes = [0u8; 12];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG unavailable");
    hex::encode(bytes)
}

/// Check that a recording id matches `^[a-f0-9]{24}$`.
pub fn is_valid_recording_id(id: &str) -> bool {
    id.len() == 24
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Downmix interleaved multi-channel `f32` samples to mono.
pub fn downmix_to_mono_f32(samples: &[f32], channels: u16) -> Result<Vec<f32>, AudioError> {
    if channels == 0 {
        return Err(AudioError::InvalidChannels(channels));
    }
    let ch = channels as usize;
    if ch == 1 {
        return Ok(samples.to_vec());
    }
    if samples.len() % ch != 0 {
        return Err(AudioError::InvalidPcm(format!(
            "interleaved buffer length {} is not divisible by {ch} channels",
            samples.len()
        )));
    }
    let mut mono = Vec::with_capacity(samples.len() / ch);
    for frame in samples.chunks_exact(ch) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push(sum / ch as f32);
    }
    Ok(mono)
}

/// Linearly resample mono `f32` samples from `src_rate` to `dst_rate`.
pub fn resample_linear_f32(
    mono: &[f32],
    src_rate: u32,
    dst_rate: u32,
) -> Result<Vec<f32>, AudioError> {
    if src_rate == 0 {
        return Err(AudioError::InvalidSampleRate(src_rate));
    }
    if dst_rate == 0 {
        return Err(AudioError::InvalidSampleRate(dst_rate));
    }
    if mono.is_empty() || src_rate == dst_rate {
        return Ok(mono.to_vec());
    }
    if mono.len() == 1 {
        return Ok(mono.to_vec());
    }
    let ratio = src_rate as f64 / dst_rate as f64;
    let out_len = ((mono.len() as f64) * (dst_rate as f64) / (src_rate as f64))
        .round()
        .max(1.0) as usize;
    let mut out = Vec::with_capacity(out_len);
    let last_idx = mono.len() - 1;
    for i in 0..out_len {
        let src_pos = i as f64 * ratio;
        let idx = src_pos.floor() as usize;
        if idx >= last_idx {
            out.push(mono[last_idx]);
        } else {
            let frac = (src_pos - idx as f64) as f32;
            out.push(mono[idx] * (1.0 - frac) + mono[idx + 1] * frac);
        }
    }
    Ok(out)
}

/// Convert mono `f32` samples in `[-1.0, 1.0]` to 16-bit signed LE PCM bytes.
/// Matches `desktop/src/pcm.js` asymmetric scaling (`-32768` for negative, `32767` for positive).
pub fn f32_to_pcm16_le(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * SAMPLE_WIDTH);
    for &sample in samples {
        let s = if sample.is_finite() { sample } else { 0.0 };
        let clipped = s.clamp(-1.0, 1.0);
        let scaled = if clipped < 0.0 {
            (clipped * 32_768.0).round()
        } else {
            (clipped * 32_767.0).round()
        };
        let pcm_i16 = scaled.clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        out.extend_from_slice(&pcm_i16.to_le_bytes());
    }
    out
}

/// Normalize arbitrary interleaved `f32` audio into standard 16kHz / 16-bit LE / mono PCM.
pub fn normalize_to_pcm16_mono_16k(
    samples: &[f32],
    src_rate: u32,
    channels: u16,
) -> Result<Vec<u8>, AudioError> {
    let mono = downmix_to_mono_f32(samples, channels)?;
    let resampled = resample_linear_f32(&mono, src_rate, SAMPLE_RATE)?;
    Ok(f32_to_pcm16_le(&resampled))
}

/// Normalize arbitrary interleaved `i16` audio into standard 16kHz / 16-bit LE / mono PCM.
pub fn normalize_i16_to_pcm16_mono_16k(
    samples: &[i16],
    src_rate: u32,
    channels: u16,
) -> Result<Vec<u8>, AudioError> {
    if channels == 0 {
        return Err(AudioError::InvalidChannels(channels));
    }
    if src_rate == 0 {
        return Err(AudioError::InvalidSampleRate(src_rate));
    }
    // Fast path: already canonical 16kHz mono i16.
    if src_rate == SAMPLE_RATE && channels == CHANNELS {
        let mut out = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        return Ok(out);
    }
    let floats: Vec<f32> = samples
        .iter()
        .map(|&s| {
            if s < 0 {
                s as f32 / 32_768.0
            } else {
                s as f32 / 32_767.0
            }
        })
        .collect();
    normalize_to_pcm16_mono_16k(&floats, src_rate, channels)
}

/// Encode raw 16kHz / 16-bit LE / mono PCM bytes as a canonical RIFF/WAVE file.
pub fn encode_wav(pcm: &[u8]) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let riff_len = 36u32.saturating_add(data_len);
    let byte_rate = SAMPLE_RATE * CHANNELS as u32 * SAMPLE_WIDTH as u32;
    let block_align = CHANNELS * SAMPLE_WIDTH as u16;
    let bits_per_sample = (SAMPLE_WIDTH * 8) as u16;

    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// Decode a RIFF/WAVE buffer strictly verifying 16kHz / 16-bit LE / mono PCM.
pub fn decode_wav_pcm16_mono_16k(wav: &[u8]) -> Result<Vec<u8>, AudioError> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err(AudioError::InvalidWav("not a RIFF/WAVE payload".into()));
    }
    let mut pos = 12usize;
    let mut fmt_ok = false;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= wav.len() {
        let chunk_id = &wav[pos..pos + 4];
        let chunk_size =
            u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]) as usize;
        pos += 8;
        let end = pos.saturating_add(chunk_size);
        if end > wav.len() {
            if chunk_id == b"data" && fmt_ok {
                data_slice = Some(&wav[pos..]);
                break;
            }
            return Err(AudioError::InvalidWav("truncated WAVE chunk".into()));
        }
        if chunk_id == b"fmt " {
            if chunk_size < 16 {
                return Err(AudioError::InvalidWav("invalid fmt chunk".into()));
            }
            let fmt = u16::from_le_bytes([wav[pos], wav[pos + 1]]);
            let ch = u16::from_le_bytes([wav[pos + 2], wav[pos + 3]]);
            let rate = u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]);
            let bits = u16::from_le_bytes([wav[pos + 14], wav[pos + 15]]);
            if fmt != 1 || ch != CHANNELS || rate != SAMPLE_RATE || bits != 16 {
                return Err(AudioError::InvalidWav(format!(
                    "expected PCM16 mono 16kHz, got fmt={fmt} ch={ch} rate={rate} bits={bits}"
                )));
            }
            fmt_ok = true;
        } else if chunk_id == b"data" {
            data_slice = Some(&wav[pos..end]);
            if fmt_ok {
                break;
            }
        }
        pos = end + (chunk_size & 1);
    }

    if !fmt_ok {
        return Err(AudioError::InvalidWav("missing fmt chunk".into()));
    }
    let pcm = data_slice.ok_or_else(|| AudioError::InvalidWav("missing data chunk".into()))?;
    if pcm.is_empty() || pcm.len() % 2 != 0 {
        return Err(AudioError::InvalidWav(
            "WAVE PCM data must be non-empty and even-length".into(),
        ));
    }
    Ok(pcm.to_vec())
}

/// Completed PCM chunk ready for durable queueing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PcmChunk {
    pub recording_id: String,
    pub started_at_ms: i64,
    pub pcm: Vec<u8>,
}

/// Accumulates canonical 16kHz / 16-bit LE / mono PCM and splits into bounded chunks.
pub struct PcmChunker {
    chunk_bytes: usize,
    buf: Vec<u8>,
    started_at_ms: Option<i64>,
    current_id: Option<String>,
}

impl PcmChunker {
    pub fn new(chunk_bytes: usize) -> Result<Self, AudioError> {
        if chunk_bytes == 0 || chunk_bytes % SAMPLE_WIDTH != 0 || chunk_bytes > MAX_CLIP_BYTES {
            return Err(AudioError::InvalidPcm(format!(
                "chunk_bytes must be even and in 2..={MAX_CLIP_BYTES}, got {chunk_bytes}"
            )));
        }
        Ok(Self {
            chunk_bytes,
            buf: Vec::with_capacity(chunk_bytes),
            started_at_ms: None,
            current_id: None,
        })
    }

    pub fn from_duration_secs(secs: u32) -> Result<Self, AudioError> {
        if secs == 0 || secs > MAX_CLIP_DURATION_SECS {
            return Err(AudioError::InvalidPcm(format!(
                "chunk duration must be 1..={MAX_CLIP_DURATION_SECS}s, got {secs}"
            )));
        }
        Self::new(secs as usize * BYTES_PER_SECOND)
    }

    pub fn push(&mut self, pcm: &[u8], timestamp_ms: i64) -> Result<Vec<PcmChunk>, AudioError> {
        if pcm.is_empty() {
            return Ok(Vec::new());
        }
        if pcm.len() % SAMPLE_WIDTH != 0 {
            return Err(AudioError::InvalidPcm(
                "PCM bytes must be aligned to 16-bit samples".into(),
            ));
        }

        let mut ready = Vec::new();
        let mut offset = 0usize;
        while offset < pcm.len() {
            if self.started_at_ms.is_none() {
                let sample_offset_ms = ((offset / SAMPLE_WIDTH) as i64 * 1000) / SAMPLE_RATE as i64;
                self.started_at_ms = Some(timestamp_ms + sample_offset_ms);
                self.current_id = Some(generate_recording_id());
            }
            let remaining = self.chunk_bytes - self.buf.len();
            let take = remaining.min(pcm.len() - offset);
            self.buf.extend_from_slice(&pcm[offset..offset + take]);
            offset += take;

            if self.buf.len() == self.chunk_bytes {
                let mut chunk = self.drain_current();
                let cut = pause_boundary(&chunk.pcm);
                if cut < chunk.pcm.len() {
                    self.buf.extend_from_slice(&chunk.pcm[cut..]);
                    chunk.pcm.truncate(cut);
                    self.started_at_ms = Some(chunk.started_at_ms + (cut / 32) as i64);
                    self.current_id = Some(generate_recording_id());
                }
                ready.push(chunk);
            }
        }
        Ok(ready)
    }

    /// Flush any buffered partial PCM without dropping audio (used on stop/target-switch).
    pub fn flush(&mut self) -> Option<PcmChunk> {
        if self.buf.is_empty() {
            return None;
        }
        Some(self.drain_current())
    }

    pub fn buffered_bytes(&self) -> usize {
        self.buf.len()
    }

    fn drain_current(&mut self) -> PcmChunk {
        let pcm = std::mem::replace(&mut self.buf, Vec::with_capacity(self.chunk_bytes));
        let started_at_ms = self.started_at_ms.take().unwrap_or(0);
        let recording_id = self.current_id.take().unwrap_or_else(generate_recording_id);
        PcmChunk {
            recording_id,
            started_at_ms,
            pcm,
        }
    }
}

// Keep the last phrase together if a 200 ms pause precedes a hard cut.
// Match Android. Use only whole 20 ms frames and never duplicate samples.
fn pause_boundary(pcm: &[u8]) -> usize {
    const FRAME: usize = BYTES_PER_SECOND / 50;
    if pcm.len() < 3 * BYTES_PER_SECOND || pcm.len() % FRAME != 0 {
        return pcm.len();
    }
    let mut quiet = 0;
    for (i, frame) in pcm.rchunks_exact(FRAME).take(75).enumerate() {
        let power: i64 = frame
            .chunks_exact(2)
            .map(|p| i64::from(i16::from_le_bytes([p[0], p[1]])).pow(2))
            .sum();
        quiet = if power < 100 * 100 * 320 {
            quiet + 1
        } else {
            0
        };
        if quiet == 10 {
            if i == 9 {
                break;
            }
            return pcm.len() - (i + 1 - 5) * FRAME;
        }
    }
    pcm.len()
}

/// Monotonic clip clock ported from `desktop/src/clip-time.js`.
///
/// Uses a monotonic tick offset during a recording session so NTP adjustments
/// don't scramble clip timestamps, and re-anchors after wall-clock jumps or sleep/wake.
#[derive(Debug, Clone)]
pub struct ClipClock {
    offset_ms: Option<i64>,
    resync_threshold_ms: i64,
}

impl ClipClock {
    pub fn new(resync_threshold_ms: i64) -> Self {
        Self {
            offset_ms: None,
            resync_threshold_ms: resync_threshold_ms.max(100),
        }
    }

    pub fn default_clock() -> Self {
        Self::new(2_000)
    }

    pub fn sample(&mut self, wall_ms: i64, mono_ms: i64) -> i64 {
        let current = wall_ms - mono_ms;
        match self.offset_ms {
            None => self.offset_ms = Some(current),
            Some(prev) if (current - prev).abs() > self.resync_threshold_ms => {
                self.offset_ms = Some(current);
            }
            Some(_) => {}
        }
        mono_ms + self.offset_ms.unwrap()
    }

    pub fn reset(&mut self) {
        self.offset_ms = None;
    }
}

/// Raw audio frame yielded by an `AudioCaptureSource`.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
    pub captured_at_ms: i64,
}

/// Pluggable cross-platform microphone capture trait.
pub trait AudioCaptureSource: Send {
    fn device_name(&self) -> String;
    fn follows_default(&self) -> bool {
        true
    }
    fn start(&mut self) -> Result<(), AudioError>;
    fn next_frame(&mut self) -> Result<Option<CapturedFrame>, AudioError>;
    fn stop(&mut self) -> Result<(), AudioError>;
    fn is_active(&self) -> bool;
}

/// Deterministic test capture source that tracks handle open/release counts for unit tests.
#[derive(Debug, Clone)]
pub struct DeterministicTestSource {
    name: String,
    active: bool,
    frames: Vec<CapturedFrame>,
    cursor: usize,
    stats: Arc<Mutex<TestSourceStats>>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TestSourceStats {
    pub open_count: usize,
    pub close_count: usize,
    pub handle_held: bool,
}

impl DeterministicTestSource {
    pub fn new(name: impl Into<String>, frames: Vec<CapturedFrame>) -> Self {
        Self {
            name: name.into(),
            active: false,
            frames,
            cursor: 0,
            stats: Arc::new(Mutex::new(TestSourceStats::default())),
        }
    }

    pub fn sine_wave(
        name: impl Into<String>,
        sample_rate: u32,
        channels: u16,
        duration_ms: u32,
        freq_hz: f32,
        start_ms: i64,
    ) -> Self {
        let total_frames = ((sample_rate as u64 * duration_ms as u64) / 1000) as usize;
        let mut samples = Vec::with_capacity(total_frames * channels as usize);
        for i in 0..total_frames {
            let t = i as f32 / sample_rate as f32;
            let v = (2.0 * std::f32::consts::PI * freq_hz * t).sin() * 0.5;
            for _ in 0..channels {
                samples.push(v);
            }
        }
        Self::new(
            name,
            vec![CapturedFrame {
                samples,
                sample_rate,
                channels,
                captured_at_ms: start_ms,
            }],
        )
    }

    pub fn stats(&self) -> TestSourceStats {
        self.stats.lock().unwrap().clone()
    }
}

impl AudioCaptureSource for DeterministicTestSource {
    fn device_name(&self) -> String {
        self.name.clone()
    }

    fn start(&mut self) -> Result<(), AudioError> {
        self.active = true;
        let mut st = self.stats.lock().unwrap();
        st.open_count += 1;
        st.handle_held = true;
        Ok(())
    }

    fn next_frame(&mut self) -> Result<Option<CapturedFrame>, AudioError> {
        if !self.active || self.cursor >= self.frames.len() {
            return Ok(None);
        }
        let frame = self.frames[self.cursor].clone();
        self.cursor += 1;
        Ok(Some(frame))
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        if self.active {
            self.active = false;
            let mut st = self.stats.lock().unwrap();
            st.close_count += 1;
            st.handle_held = false;
        }
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.active
    }
}
