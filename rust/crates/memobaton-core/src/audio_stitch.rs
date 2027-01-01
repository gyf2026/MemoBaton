//! Contiguous PCM stitching, tail carry-over, and cross-clip span mapping for
//! immutable 10s WAV recordings (Audio Plan A).

use crate::asr::AsrUtterance;
use crate::speaker;
use crate::store::{to_iso, PendingTranscription};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use std::ops::Range;
use std::time::{Duration, Instant};

/// 16 kHz * 16-bit signed LE mono = 32 bytes per millisecond.
pub const BYTES_PER_MS: usize = 32;
/// Default maximum duration pulled into a single contiguous stitching batch.
pub const DEFAULT_BATCH_MAX_DURATION_S: f64 = 60.0;
/// Maximum allowed wall-clock gap (or negative overlap) between consecutive clips
/// to still treat them as contiguous speech.
pub const CONTIGUOUS_GAP_TOLERANCE_MS: i64 = 1_500;
/// Maximum buffered duration allowed before flushing an open active-speech tail.
pub const MAX_TAIL_BUFFER_MS: u64 = 30_000;
/// Maximum wall-clock wait for the next contiguous clip before flushing an open tail.
pub const TAIL_HOLD_TIMEOUT: Duration = Duration::from_secs(12);
/// Trailing silence window matching `speech_ranges` hangover (27 * 30 ms = 810 ms).
const FRAME_MS: usize = 30;
const FRAME_BYTES: usize = FRAME_MS * BYTES_PER_MS;
const TRAILING_QUIET_FRAMES: usize = 27;
const ONSET_FRAMES: usize = 3;

/// Parse an RFC3339 timestamp to Unix milliseconds.
pub fn parse_rfc3339_ms(ts: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(ts)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

/// Return true if clip B starting at `next_start_ms` is contiguous with clip A ending
/// at `prev_end_ms` (within `±CONTIGUOUS_GAP_TOLERANCE_MS`).
pub fn is_contiguous(prev_end_ms: i64, next_start_ms: i64) -> bool {
    let gap = next_start_ms.saturating_sub(prev_end_ms);
    (-CONTIGUOUS_GAP_TOLERANCE_MS..=CONTIGUOUS_GAP_TOLERANCE_MS).contains(&gap)
}

/// Slice of an immutable WAV clip contributing to a stitched PCM buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipSlice {
    pub audio_id: i64,
    pub source_id: i64,
    /// RFC3339 start timestamp of this slice.
    pub started_at: String,
    /// RFC3339 end timestamp of this slice.
    pub ended_at: String,
    /// Start byte offset within the stitched PCM buffer.
    pub buffer_start_byte: usize,
    /// Length in bytes within the stitched PCM buffer.
    pub buffer_len_bytes: usize,
    /// Start offset (ms) inside the original immutable WAV clip.
    pub clip_offset_ms: u64,
    /// Original immutable clip `started_at` (RFC3339) for store validation.
    pub orig_started_at: String,
    /// Original immutable clip `ended_at` (RFC3339).
    pub orig_ended_at: String,
}

impl ClipSlice {
    pub fn buffer_end_byte(&self) -> usize {
        self.buffer_start_byte.saturating_add(self.buffer_len_bytes)
    }

    pub fn end_ms(&self) -> Option<i64> {
        parse_rfc3339_ms(&self.ended_at)
    }
}

/// Per-clip span persisted in `segment_audio_spans`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSpan {
    pub audio_id: i64,
    pub seq: i64,
    /// Start offset (ms) inside the immutable WAV clip.
    pub offset_ms: i64,
    /// Duration (ms) inside the immutable WAV clip.
    pub duration_ms: i64,
}

/// In-memory per-`source_id` trailing active-speech buffer held between batches.
#[derive(Debug, Clone)]
pub struct TailCarry {
    pub source_id: i64,
    pub base_started_at: String,
    pub clips: Vec<ClipSlice>,
    pub pcm: Vec<u8>,
    pub last_updated: Instant,
}

impl TailCarry {
    pub fn duration_ms(&self) -> u64 {
        (self.pcm.len() / BYTES_PER_MS) as u64
    }

    pub fn end_ms(&self) -> Option<i64> {
        if let Some(max_end) = self.clips.iter().filter_map(|c| c.end_ms()).max() {
            return Some(max_end);
        }
        parse_rfc3339_ms(&self.base_started_at).map(|b| b.saturating_add(self.duration_ms() as i64))
    }

    pub fn audio_ids(&self) -> Vec<i64> {
        let mut ids = Vec::with_capacity(self.clips.len());
        for c in &self.clips {
            if !ids.contains(&c.audio_id) {
                ids.push(c.audio_id);
            }
        }
        ids
    }

    pub fn is_compatible_with(&self, source_id: i64, next_started_at: &str) -> bool {
        if self.source_id != source_id {
            return false;
        }
        match (self.end_ms(), parse_rfc3339_ms(next_started_at)) {
            (Some(prev_end), Some(next_start)) => is_contiguous(prev_end, next_start),
            _ => false,
        }
    }

    pub fn is_timed_out(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_updated) >= TAIL_HOLD_TIMEOUT
    }

    pub fn deadline(&self) -> Instant {
        self.last_updated + TAIL_HOLD_TIMEOUT
    }
}

/// Loaded clip ready to be appended into a [`StitchedBuffer`].
#[derive(Debug, Clone)]
pub struct ClipInput {
    pub audio_id: i64,
    pub source_id: i64,
    pub started_at: String,
    pub ended_at: String,
    pub pcm: Vec<u8>,
}

impl ClipInput {
    pub fn from_job(job: &PendingTranscription, pcm: Vec<u8>) -> Self {
        Self {
            audio_id: job.audio_id,
            source_id: job.source_id,
            started_at: job.started_at.clone(),
            ended_at: job.ended_at.clone(),
            pcm,
        }
    }
}

/// A contiguous PCM buffer stitched from zero or one [`TailCarry`] plus one or more clips.
#[derive(Debug, Clone)]
pub struct StitchedBuffer {
    pub source_id: i64,
    pub base_started_at: String,
    pub clips: Vec<ClipSlice>,
    pub pcm: Vec<u8>,
}

impl StitchedBuffer {
    pub fn duration_ms(&self) -> u64 {
        (self.pcm.len() / BYTES_PER_MS) as u64
    }

    pub fn end_ms(&self) -> Option<i64> {
        if let Some(max_end) = self.clips.iter().filter_map(|c| c.end_ms()).max() {
            return Some(max_end);
        }
        parse_rfc3339_ms(&self.base_started_at).map(|b| b.saturating_add(self.duration_ms() as i64))
    }

    pub fn all_audio_ids(&self) -> Vec<i64> {
        let mut ids = Vec::with_capacity(self.clips.len());
        for c in &self.clips {
            if !ids.contains(&c.audio_id) {
                ids.push(c.audio_id);
            }
        }
        ids
    }

    pub fn max_audio_id(&self) -> i64 {
        self.clips.iter().map(|c| c.audio_id).max().unwrap_or(0)
    }

    /// Build a stitched buffer starting from an optional compatible [`TailCarry`] and appending
    /// contiguous `clips`. Stops before the first non-contiguous clip and returns any leftover
    /// clips untouched.
    pub fn stitch(tail: Option<TailCarry>, clips: Vec<ClipInput>) -> (Self, Vec<ClipInput>) {
        let mut buf = if let Some(t) = tail {
            Self {
                source_id: t.source_id,
                base_started_at: t.base_started_at,
                clips: t.clips,
                pcm: t.pcm,
            }
        } else {
            let Some(first) = clips.first() else {
                panic!("StitchedBuffer::stitch requires a tail or at least one clip");
            };
            Self {
                source_id: first.source_id,
                base_started_at: first.started_at.clone(),
                clips: Vec::new(),
                pcm: Vec::new(),
            }
        };

        let mut leftover = Vec::new();
        let mut stopped = false;

        for clip in clips {
            if stopped {
                leftover.push(clip);
                continue;
            }
            if clip.source_id != buf.source_id {
                stopped = true;
                leftover.push(clip);
                continue;
            }
            // Skip clips already carried in the buffer (e.g. tail audio_id still in DB queue).
            if buf.clips.iter().any(|c| c.audio_id == clip.audio_id) {
                continue;
            }
            if !buf.clips.is_empty() {
                let prev_end = buf.end_ms();
                let next_start = parse_rfc3339_ms(&clip.started_at);
                let ok = match (prev_end, next_start) {
                    (Some(pe), Some(ns)) => is_contiguous(pe, ns),
                    _ => false,
                };
                if !ok {
                    stopped = true;
                    leftover.push(clip);
                    continue;
                }
                // Align positive gaps with silence padding and negative gaps (overlap)
                // by trimming the duplicated prefix from the incoming clip so wall-clock
                // offsets do not drift forward.
                let mut trim_bytes = 0usize;
                if let (Some(pe), Some(ns)) = (prev_end, next_start) {
                    let gap_ms = ns - pe;
                    if gap_ms > 0 {
                        buf.pcm
                            .resize(buf.pcm.len() + (gap_ms as usize) * BYTES_PER_MS, 0);
                    } else if gap_ms < 0 {
                        trim_bytes = ((-gap_ms) as usize).saturating_mul(BYTES_PER_MS) & !1;
                    }
                }
                let aligned_len = clip.pcm.len() & !1;
                if trim_bytes >= aligned_len {
                    // Fully overlapped by the previous clip: still record it with 0 length so
                    // the worker marks it completed instead of leaving it stuck in the queue,
                    // while anchoring its timestamps to `prev_end` so `end_ms()` never moves backward.
                    let anchor_iso = prev_end
                        .and_then(DateTime::from_timestamp_millis)
                        .map(to_iso)
                        .unwrap_or_else(|| clip.ended_at.clone());
                    buf.clips.push(ClipSlice {
                        audio_id: clip.audio_id,
                        source_id: clip.source_id,
                        started_at: anchor_iso.clone(),
                        ended_at: anchor_iso,
                        buffer_start_byte: buf.pcm.len(),
                        buffer_len_bytes: 0,
                        clip_offset_ms: (aligned_len / BYTES_PER_MS) as u64,
                        orig_started_at: clip.started_at,
                        orig_ended_at: clip.ended_at,
                    });
                    continue;
                }
                let slice_pcm = &clip.pcm[trim_bytes..aligned_len];
                let buffer_start_byte = buf.pcm.len();
                buf.pcm.extend_from_slice(slice_pcm);
                let clip_offset_ms = (trim_bytes / BYTES_PER_MS) as u64;
                let adjusted_start_iso = parse_rfc3339_ms(&clip.started_at)
                    .and_then(|ms| DateTime::from_timestamp_millis(ms + clip_offset_ms as i64))
                    .map(to_iso)
                    .unwrap_or_else(|| clip.started_at.clone());
                let ended_at = parse_rfc3339_ms(&adjusted_start_iso)
                    .and_then(|ms| {
                        DateTime::from_timestamp_millis(ms + (slice_pcm.len() / BYTES_PER_MS) as i64)
                    })
                    .map(to_iso)
                    .unwrap_or_else(|| clip.ended_at.clone());
                buf.clips.push(ClipSlice {
                    audio_id: clip.audio_id,
                    source_id: clip.source_id,
                    started_at: adjusted_start_iso,
                    ended_at,
                    buffer_start_byte,
                    buffer_len_bytes: slice_pcm.len(),
                    clip_offset_ms,
                    orig_started_at: clip.started_at,
                    orig_ended_at: clip.ended_at,
                });
                continue;
            } else {
                buf.base_started_at = clip.started_at.clone();
            }

            let aligned_len = clip.pcm.len() & !1;
            let buffer_start_byte = buf.pcm.len();
            buf.pcm.extend_from_slice(&clip.pcm[..aligned_len]);
            let ended_at = parse_rfc3339_ms(&clip.started_at)
                .and_then(|ms| DateTime::from_timestamp_millis(ms + (aligned_len / BYTES_PER_MS) as i64))
                .map(to_iso)
                .unwrap_or_else(|| clip.ended_at.clone());
            buf.clips.push(ClipSlice {
                audio_id: clip.audio_id,
                source_id: clip.source_id,
                started_at: clip.started_at.clone(),
                ended_at,
                buffer_start_byte,
                buffer_len_bytes: aligned_len,
                clip_offset_ms: 0,
                orig_started_at: clip.started_at,
                orig_ended_at: clip.ended_at,
            });
        }

        (buf, leftover)
    }

    /// Slice a trailing region starting at `start_byte` into a new [`TailCarry`].
    pub fn slice_tail(&self, start_byte: usize, last_updated: Instant) -> Option<TailCarry> {
        let start_byte = (start_byte.min(self.pcm.len())) & !1;
        if start_byte >= self.pcm.len() {
            return None;
        }
        let base_ms = parse_rfc3339_ms(&self.base_started_at);
        let new_base = base_ms
            .and_then(|b| DateTime::from_timestamp_millis(b + (start_byte / BYTES_PER_MS) as i64))
            .map(to_iso)
            .unwrap_or_else(|| self.base_started_at.clone());

        let mut new_clips = Vec::new();
        for clip in &self.clips {
            let cs = clip.buffer_start_byte;
            let ce = clip.buffer_end_byte();
            if ce <= start_byte {
                continue;
            }
            let ov_start = cs.max(start_byte);
            let skip_bytes = ov_start - cs;
            let skip_ms = (skip_bytes / BYTES_PER_MS) as u64;
            let new_len = ce - ov_start;
            let new_started_at = parse_rfc3339_ms(&clip.started_at)
                .and_then(|ms| DateTime::from_timestamp_millis(ms + skip_ms as i64))
                .map(to_iso)
                .unwrap_or_else(|| clip.started_at.clone());
            new_clips.push(ClipSlice {
                audio_id: clip.audio_id,
                source_id: clip.source_id,
                started_at: new_started_at,
                ended_at: clip.ended_at.clone(),
                buffer_start_byte: ov_start - start_byte,
                buffer_len_bytes: new_len,
                clip_offset_ms: clip.clip_offset_ms + skip_ms,
                orig_started_at: clip.orig_started_at.clone(),
                orig_ended_at: clip.orig_ended_at.clone(),
            });
        }
        if new_clips.is_empty() {
            return None;
        }
        Some(TailCarry {
            source_id: self.source_id,
            base_started_at: new_base,
            clips: new_clips,
            pcm: self.pcm[start_byte..].to_vec(),
            last_updated,
        })
    }

    /// Map an utterance `[start_ms, end_ms]` (relative to `self.base_started_at`) back to
    /// exact per-clip [`AudioSpan`] entries for `segment_audio_spans`.
    pub fn map_utterance_spans(&self, start_ms: u64, end_ms: u64) -> Vec<AudioSpan> {
        let clamped_end_ms = end_ms.max(start_ms);
        let start_byte = (start_ms as usize).saturating_mul(BYTES_PER_MS).min(self.pcm.len());
        let end_byte = (clamped_end_ms as usize)
            .saturating_mul(BYTES_PER_MS)
            .min(self.pcm.len());

        let mut spans: Vec<AudioSpan> = Vec::new();
        for clip in &self.clips {
            let cs = clip.buffer_start_byte;
            let ce = clip.buffer_end_byte();
            let ov_start = start_byte.max(cs);
            let ov_end = end_byte.min(ce);
            if ov_end <= ov_start {
                continue;
            }
            let offset_ms = clip
                .clip_offset_ms
                .saturating_add(((ov_start - cs) / BYTES_PER_MS) as u64)
                as i64;
            let duration_ms = ((ov_end - ov_start) / BYTES_PER_MS) as i64;
            if duration_ms <= 0 {
                continue;
            }
            if let Some(existing) = spans.iter_mut().find(|s| s.audio_id == clip.audio_id) {
                let prev_end = existing.offset_ms + existing.duration_ms;
                let new_start = existing.offset_ms.min(offset_ms);
                let new_end = prev_end.max(offset_ms + duration_ms);
                existing.offset_ms = new_start;
                existing.duration_ms = new_end - new_start;
            } else {
                let seq = spans.len() as i64;
                spans.push(AudioSpan {
                    audio_id: clip.audio_id,
                    seq,
                    offset_ms,
                    duration_ms,
                });
            }
        }

        if spans.is_empty() {
            // Fallback when an utterance lies wholly inside a tiny gap or has zero duration.
            let fallback = self
                .clips
                .iter()
                .rev()
                .find(|c| c.buffer_start_byte <= start_byte)
                .or_else(|| self.clips.first());
            if let Some(clip) = fallback {
                let rel_ms = start_byte
                    .saturating_sub(clip.buffer_start_byte)
                    .min(clip.buffer_len_bytes)
                    / BYTES_PER_MS;
                let max_dur_ms = (clip.buffer_len_bytes / BYTES_PER_MS).saturating_sub(rel_ms);
                let dur_ms = clamped_end_ms
                    .saturating_sub(start_ms)
                    .min(max_dur_ms as u64)
                    .max(if max_dur_ms > 0 { 1 } else { 0 });
                spans.push(AudioSpan {
                    audio_id: clip.audio_id,
                    seq: 0,
                    offset_ms: clip.clip_offset_ms.saturating_add(rel_ms as u64) as i64,
                    duration_ms: dur_ms as i64,
                });
            }
        }
        spans
    }

    /// Convert an utterance into absolute timestamps + [`AudioSpan`] mappings.
    pub fn build_stitched_utterance(
        &self,
        utterance: AsrUtterance,
        speaker_label: Option<String>,
    ) -> Option<StitchedUtterance> {
        let spans = self.map_utterance_spans(utterance.start_ms, utterance.end_ms);
        let primary_audio_id = spans.first()?.audio_id;
        let base_dt = DateTime::parse_from_rfc3339(&self.base_started_at)
            .ok()
            .map(|dt| dt.with_timezone(&Utc));
        let (started_at, ended_at) = if let Some(b) = base_dt {
            let s = b + ChronoDuration::milliseconds(utterance.start_ms as i64);
            let e = b + ChronoDuration::milliseconds(utterance.end_ms.max(utterance.start_ms) as i64);
            (to_iso(s), to_iso(e))
        } else {
            let fallback = self.clips.first()?;
            (fallback.orig_started_at.clone(), fallback.orig_ended_at.clone())
        };
        Some(StitchedUtterance {
            utterance,
            speaker_label,
            started_at,
            ended_at,
            primary_audio_id,
            spans,
        })
    }
}

/// Output utterance prepared for atomic persistence via `Store::commit_stitched_recognition`.
#[derive(Debug, Clone)]
pub struct StitchedUtterance {
    pub utterance: AsrUtterance,
    pub speaker_label: Option<String>,
    pub started_at: String,
    pub ended_at: String,
    pub primary_audio_id: i64,
    pub spans: Vec<AudioSpan>,
}

/// Decision produced by [`plan_stitched_work`].
#[derive(Debug)]
pub struct StitchPlan {
    /// Complete speech ranges to transcribe & commit immediately.
    pub process_ranges: Vec<Range<usize>>,
    /// Unfinished trailing active-speech buffer to carry over into the next batch, if any.
    pub hold_tail: Option<TailCarry>,
    /// `audio_id`s fully covered by `process_ranges` (or silence) and safe to dequeue now.
    pub completed_audio_ids: Vec<i64>,
}

fn frame_rms(pcm: &[u8]) -> f32 {
    let power = pcm
        .chunks_exact(2)
        .map(|p| (i16::from_le_bytes([p[0], p[1]]) as f32 / 32_768.).powi(2))
        .sum::<f32>();
    (power / (pcm.len() / 2).max(1) as f32).sqrt()
}

/// Return true if `pcm` ends with active speech (no trailing silence >= ~810 ms).
/// Mirrors `speech_ranges::ranges` noise-floor thresholding so boundary decisions stay consistent.
pub fn ends_with_active_speech(pcm: &[u8]) -> bool {
    let levels: Vec<f32> = pcm.chunks(FRAME_BYTES).map(frame_rms).collect();
    if levels.is_empty() {
        return false;
    }
    let peak = levels.iter().copied().fold(0.0f32, f32::max);
    if peak < 0.0015 {
        return false;
    }
    let mut ranked = levels.clone();
    let tenth = ranked.len() / 10;
    let floor = *ranked.select_nth_unstable_by(tenth, f32::total_cmp).1;
    let threshold = if peak >= 3.0 * floor {
        (3.0 * floor).clamp(0.001, 0.008)
    } else {
        0.008
    };
    let tail_start = levels.len().saturating_sub(TRAILING_QUIET_FRAMES);
    let active_in_tail = levels[tail_start..].iter().filter(|&&l| l >= threshold).count();
    active_in_tail >= ONSET_FRAMES
}

/// Split a stitched buffer into complete speech ranges to process now and an optional
/// unfinished trailing active-speech [`TailCarry`].
///
/// Tail carry-over fires only when ALL hold:
/// - `buffer` ends with active speech (no trailing silence >= ~810 ms),
/// - `buffer.duration_ms() < MAX_TAIL_BUFFER_MS` (30 s),
/// - `!manual_flush`, and
/// - `!timed_out`.
pub fn plan_stitched_work(
    buffer: &StitchedBuffer,
    manual_flush: bool,
    timed_out: bool,
    tail_last_updated: Instant,
) -> StitchPlan {
    let mut ranges = speaker::speech_ranges(&buffer.pcm);
    let all_ids = buffer.all_audio_ids();
    let can_hold = !manual_flush
        && !timed_out
        && buffer.duration_ms() < MAX_TAIL_BUFFER_MS
        && ends_with_active_speech(&buffer.pcm);

    if !can_hold {
        return StitchPlan {
            process_ranges: ranges,
            hold_tail: None,
            completed_audio_ids: all_ids,
        };
    }

    let tail_start_byte = if let Some(last) = ranges.last() {
        if last.end >= buffer.pcm.len().saturating_sub(FRAME_BYTES) {
            // The final detected speech run touches the end of the buffer — hold the whole run.
            let popped = ranges.pop().expect("checked above");
            popped.start
        } else {
            // A short nascent onset (<10 voiced frames) started after the last complete run.
            last.end
        }
    } else {
        // Active onset exists in the tail even though no 10-frame run finished yet.
        buffer
            .pcm
            .len()
            .saturating_sub(TRAILING_QUIET_FRAMES * FRAME_BYTES)
            & !1
    };

    let hold_tail = buffer.slice_tail(tail_start_byte, tail_last_updated);
    let held_ids = hold_tail
        .as_ref()
        .map(TailCarry::audio_ids)
        .unwrap_or_default();
    let completed_audio_ids = all_ids
        .into_iter()
        .filter(|id| !held_ids.contains(id))
        .collect();

    StitchPlan {
        process_ranges: ranges,
        hold_tail,
        completed_audio_ids,
    }
}

/// Filter `jobs` against a pending flush flag and build contiguous clip inputs up to
/// `max_duration_ms`. Useful for worker batching.
pub fn select_contiguous_jobs(
    jobs: &[PendingTranscription],
    max_duration_s: f64,
) -> Vec<PendingTranscription> {
    let mut out: Vec<PendingTranscription> = Vec::new();
    let mut total_s = 0.0f64;
    let mut prev_end_ms: Option<i64> = None;
    let max_s = max_duration_s.max(0.0);

    for job in jobs {
        if let Some(first) = out.first() {
            if job.source_id != first.source_id {
                break;
            }
            let next_start = parse_rfc3339_ms(&job.started_at);
            if !matches!((prev_end_ms, next_start), (Some(pe), Some(ns)) if is_contiguous(pe, ns)) {
                break;
            }
            if max_s > 0.0 && total_s + job.duration_s > max_s {
                break;
            }
        }
        total_s += job.duration_s.max(0.0);
        prev_end_ms = parse_rfc3339_ms(&job.ended_at).or_else(|| {
            parse_rfc3339_ms(&job.started_at)
                .map(|s| s.saturating_add((job.duration_s.max(0.0) * 1000.0).round() as i64))
        });
        out.push(job.clone());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amp: i16, ms: usize) -> Vec<u8> {
        amp.to_le_bytes().repeat(ms * 16)
    }

    fn iso_at(base_ms: i64, offset_ms: i64) -> String {
        to_iso(DateTime::from_timestamp_millis(base_ms + offset_ms).unwrap())
    }

    fn clip(audio_id: i64, source_id: i64, base_ms: i64, start_off_ms: i64, pcm: Vec<u8>) -> ClipInput {
        let dur_ms = (pcm.len() / BYTES_PER_MS) as i64;
        ClipInput {
            audio_id,
            source_id,
            started_at: iso_at(base_ms, start_off_ms),
            ended_at: iso_at(base_ms, start_off_ms + dur_ms),
            pcm,
        }
    }

    #[test]
    fn continuous_15s_speech_across_two_10s_clips_stitches_into_one_range() {
        let base_ms = 1_700_000_000_000i64;
        // Clip 1: 10s continuous speech.
        let c1 = clip(1, 10, base_ms, 0, tone(1200, 10_000));
        // Clip 2: 5s continuous speech followed by 5s silence.
        let mut p2 = tone(1200, 5_000);
        p2.extend(tone(0, 5_000));
        let c2 = clip(2, 10, base_ms, 10_000, p2);

        let (stitched, leftover) = StitchedBuffer::stitch(None, vec![c1, c2]);
        assert!(leftover.is_empty());
        assert_eq!(stitched.duration_ms(), 20_000);

        let plan = plan_stitched_work(&stitched, false, false, Instant::now());
        assert!(plan.hold_tail.is_none());
        assert_eq!(plan.completed_audio_ids, vec![1, 2]);
        assert_eq!(plan.process_ranges.len(), 1);
        let range = &plan.process_ranges[0];
        assert_eq!(range.start, 0);
        assert!(range.end >= 15_000 * BYTES_PER_MS);
        assert!(range.end <= 16_000 * BYTES_PER_MS);

        let spans = stitched.map_utterance_spans(0, 15_000);
        assert_eq!(
            spans,
            vec![
                AudioSpan {
                    audio_id: 1,
                    seq: 0,
                    offset_ms: 0,
                    duration_ms: 10_000,
                },
                AudioSpan {
                    audio_id: 2,
                    seq: 1,
                    offset_ms: 0,
                    duration_ms: 5_000,
                },
            ]
        );
    }

    #[test]
    fn tail_carry_holds_active_boundary_tail_and_flushes_on_next_clip_or_timeout_or_manual() {
        let base_ms = 1_700_000_000_000i64;
        let t0 = Instant::now();

        // Clip 1: 0..4s speech, 4..6s silence, 6..10s active speech tail.
        let mut p1 = tone(1200, 4_000);
        p1.extend(tone(0, 2_000));
        p1.extend(tone(1200, 4_000));
        let c1 = clip(1, 7, base_ms, 0, p1);
        let (buf1, _) = StitchedBuffer::stitch(None, vec![c1.clone()]);

        // Normal poll before timeout -> hold tail, process complete first range.
        let plan1 = plan_stitched_work(&buf1, false, false, t0);
        assert_eq!(plan1.process_ranges.len(), 1);
        assert!(plan1.completed_audio_ids.is_empty());
        let tail = plan1.hold_tail.expect("expected active tail to be held");
        assert_eq!(tail.audio_ids(), vec![1]);
        assert!(tail.clips[0].clip_offset_ms >= 5_700 && tail.clips[0].clip_offset_ms <= 6_100);
        let tail_offset = tail.clips[0].clip_offset_ms;

        // Next contiguous clip arrives: 3s speech continuing the tail, then 7s silence.
        let mut p2 = tone(1200, 3_000);
        p2.extend(tone(0, 7_000));
        let c2 = clip(2, 7, base_ms, 10_000, p2);
        // Include clip 1 again (simulating still-queued row in DB) to prove dedup.
        let (buf2, _) = StitchedBuffer::stitch(Some(tail.clone()), vec![c1, c2]);
        let plan2 = plan_stitched_work(&buf2, false, false, t0 + Duration::from_secs(5));
        assert!(plan2.hold_tail.is_none());
        assert_eq!(plan2.completed_audio_ids, vec![1, 2]);
        assert_eq!(plan2.process_ranges.len(), 1);

        let utt_end_ms = (plan2.process_ranges[0].end / BYTES_PER_MS) as u64;
        let spans = buf2.map_utterance_spans(0, utt_end_ms);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].audio_id, 1);
        assert_eq!(spans[0].offset_ms as u64, tail_offset);
        assert_eq!(spans[0].duration_ms as u64, 10_000 - tail_offset);
        assert_eq!(spans[1].audio_id, 2);
        assert_eq!(spans[1].offset_ms, 0);
        assert!(spans[1].duration_ms >= 3_000);

        // Timeout flush clears held tail immediately.
        let plan_timeout = plan_stitched_work(&buf1, false, true, t0);
        assert!(plan_timeout.hold_tail.is_none());
        assert_eq!(plan_timeout.completed_audio_ids, vec![1]);
        assert_eq!(plan_timeout.process_ranges.len(), 2);

        // Manual flush clears held tail immediately.
        let plan_manual = plan_stitched_work(&buf1, true, false, t0);
        assert!(plan_manual.hold_tail.is_none());
        assert_eq!(plan_manual.completed_audio_ids, vec![1]);
        assert_eq!(plan_manual.process_ranges.len(), 2);
    }

    #[test]
    fn non_contiguous_clips_are_never_stitched() {
        let base_ms = 1_700_000_000_000i64;
        assert!(is_contiguous(base_ms + 10_000, base_ms + 11_500));
        assert!(!is_contiguous(base_ms + 10_000, base_ms + 11_501));
        assert!(!is_contiguous(base_ms + 10_000, base_ms + 8_499));

        let c1 = clip(1, 3, base_ms, 0, tone(1200, 10_000));
        let c2 = clip(2, 3, base_ms, 12_000, tone(1200, 10_000)); // 2.0s gap > 1.5s

        let (stitched, leftover) = StitchedBuffer::stitch(None, vec![c1, c2]);
        assert_eq!(stitched.all_audio_ids(), vec![1]);
        assert_eq!(stitched.duration_ms(), 10_000);
        assert_eq!(leftover.len(), 1);
        assert_eq!(leftover[0].audio_id, 2);

        let plan = plan_stitched_work(&stitched, false, false, Instant::now());
        let tail = plan.hold_tail.expect("tail held");
        assert!(!tail.is_compatible_with(3, &leftover[0].started_at));
        assert!(!tail.is_compatible_with(99, &iso_at(base_ms, 10_000)));
    }

    #[test]
    fn long_continuous_speech_caps_individual_asr_units_at_30s() {
        let base_ms = 1_700_000_000_000i64;
        let clips = (0..4)
            .map(|i| clip(i + 1, 5, base_ms, i * 10_000, tone(1200, 10_000)))
            .collect();
        let (stitched, leftover) = StitchedBuffer::stitch(None, clips);
        assert!(leftover.is_empty());
        assert_eq!(stitched.duration_ms(), 40_000);

        let plan = plan_stitched_work(&stitched, false, false, Instant::now());
        assert!(plan.hold_tail.is_none());
        assert_eq!(plan.completed_audio_ids, vec![1, 2, 3, 4]);
        assert!(plan.process_ranges.len() >= 2);
        for range in &plan.process_ranges {
            assert!(
                range.len() <= 30 * 32_000,
                "range exceeded 30s cap: {} bytes",
                range.len()
            );
        }
        assert_eq!(plan.process_ranges.first().unwrap().start, 0);
        assert_eq!(plan.process_ranges.last().unwrap().end, stitched.pcm.len());
    }
}
