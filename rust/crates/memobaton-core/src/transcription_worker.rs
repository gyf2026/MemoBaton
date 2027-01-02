//! Persistent background transcription queue consumer owned by the `transcription` plugin.

use crate::asr::{AsrCancelToken, AsrError, AsrProvider, AsrRequest, AsrUtterance};
use crate::audio::decode_wav_pcm16_mono_16k;
use crate::audio_stitch::{
    self, ClipInput, StitchedBuffer, StitchedUtterance, TailCarry,
};
use crate::ops::{matching_voiceprints, VoiceprintProvider};
use crate::speaker::{self, Clusters, Sessions, Turn};
use crate::store::{resolve_safe_audio_path, PendingTranscription, Store};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const DEFAULT_ASR_TIMEOUT: Duration = Duration::from_secs(120);

pub struct TranscriptionWorker {
    stop_flag: Arc<AtomicBool>,
    cancel_token: AsrCancelToken,
    notify: Arc<Notify>,
    processed: Arc<AtomicU64>,
    failed: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl TranscriptionWorker {
    pub fn spawn(
        store: Arc<Store>,
        provider: Arc<dyn AsrProvider>,
        on_error: Arc<dyn Fn(Option<String>) + Send + Sync>,
    ) -> Self {
        Self::spawn_with_callback(store, provider, on_error, Arc::new(|| {}))
    }

    pub fn spawn_with_callback(
        store: Arc<Store>,
        provider: Arc<dyn AsrProvider>,
        on_error: Arc<dyn Fn(Option<String>) + Send + Sync>,
        on_complete: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self::spawn_with_voiceprint(store, provider, None, on_error, on_complete)
    }

    pub fn spawn_with_voiceprint(
        store: Arc<Store>,
        provider: Arc<dyn AsrProvider>,
        voiceprint: Option<Arc<dyn VoiceprintProvider>>,
        on_error: Arc<dyn Fn(Option<String>) + Send + Sync>,
        on_complete: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let cancel_token = AsrCancelToken::new();
        let notify = Arc::new(Notify::new());
        let processed = Arc::new(AtomicU64::new(0));
        let failed = Arc::new(AtomicU64::new(0));

        let handle = if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let sf = Arc::clone(&stop_flag);
            let ct = cancel_token.clone();
            let n = Arc::clone(&notify);
            let proc_cnt = Arc::clone(&processed);
            let fail_cnt = Arc::clone(&failed);
            Some(rt.spawn(async move {
                let mut sessions = Sessions::default();
                let mut tails: HashMap<i64, TailCarry> = HashMap::new();
                let mut delegate_backoff_secs: u64 = 5;
                while !sf.load(Ordering::SeqCst) {
                    // 1. Flush any held tail that timed out or received a manual flush.
                    let now = Instant::now();
                    let due_source = tails.iter().find_map(|(&src_id, tail)| {
                        let timed_out = tail.is_timed_out(now);
                        let through = tail.clips.last().map_or(0, |c| c.audio_id);
                        let manual_flush = store
                            .has_pending_flush_for_source(src_id, through)
                            .unwrap_or(false);
                        (timed_out || manual_flush).then_some((src_id, timed_out, manual_flush))
                    });
                    if let Some((src_id, timed_out, manual_flush)) = due_source {
                        if let Some(tail) = tails.remove(&src_id) {
                            let held_ids = tail.audio_ids();
                            match run_stitched_batch(
                                Arc::clone(&store),
                                Arc::clone(&provider),
                                voiceprint.clone(),
                                Some(tail),
                                Vec::new(),
                                manual_flush,
                                timed_out,
                                ct.clone(),
                                &mut sessions,
                            )
                            .await
                            {
                                Ok((next_tail, committed)) => {
                                    if let Some(t) = next_tail {
                                        tails.insert(src_id, t);
                                    }
                                    if committed > 0 {
                                        delegate_backoff_secs = 5;
                                        proc_cnt.fetch_add(committed as u64, Ordering::SeqCst);
                                        on_error(None);
                                        on_complete();
                                    }
                                }
                                Err((failed_ids, stage, msg)) => {
                                    if sf.load(Ordering::SeqCst) || ct.is_cancelled() {
                                        break;
                                    }
                                    if stage == "asr_unavailable" && msg.starts_with("delegate_offline:") {
                                        on_error(Some(msg));
                                        let wait = Duration::from_secs(delegate_backoff_secs);
                                        delegate_backoff_secs = (delegate_backoff_secs * 2).min(30);
                                        tokio::select! {
                                            _ = n.notified() => {}
                                            _ = tokio::time::sleep(wait) => {}
                                        }
                                        continue;
                                    }
                                    let ids = if failed_ids.is_empty() { held_ids } else { failed_ids };
                                    for id in &ids {
                                        let _ = store.mark_transcription_failure(*id, &stage);
                                    }
                                    fail_cnt.fetch_add(1, Ordering::SeqCst);
                                    on_error(Some(format!(
                                        "source_id={src_id} stage={stage}: {msg}"
                                    )));
                                }
                            }
                            continue;
                        }
                    }

                    // 2. Poll the top-priority contiguous batch. Skip sources that only have
                    // a held tail still waiting inside its timeout window so other sources
                    // are never starved.
                    let now_poll = Instant::now();
                    let waiting_sources: std::collections::BTreeSet<i64> = tails
                        .iter()
                        .filter(|(sid, t)| {
                            let held_ids = t.audio_ids();
                            let max_id = t.clips.last().map_or(0, |c| c.audio_id);
                            let flush = store
                                .has_pending_flush_for_source(**sid, max_id)
                                .unwrap_or(false);
                            let has_fresh = store
                                .has_pending_clip_beyond_ids(**sid, &held_ids)
                                .unwrap_or(false);
                            !flush && !has_fresh && !t.is_timed_out(now_poll)
                        })
                        .map(|(sid, _)| *sid)
                        .collect();

                    let mut batch = match store.next_pending_transcription_batch_excluding(
                        audio_stitch::DEFAULT_BATCH_MAX_DURATION_S,
                        &waiting_sources,
                    ) {
                        Ok(items) => items,
                        Err(err) => {
                            on_error(Some(format!("queue poll failed: {err}")));
                            tokio::select! {
                                _ = n.notified() => continue,
                                _ = tokio::time::sleep(POLL_INTERVAL) => continue,
                            }
                        }
                    };
                    // If all non-waiting sources are empty, fall back to checking waiting
                    // sources so newly arrived contiguous clips can append to the held tail.
                    if batch.is_empty() && !waiting_sources.is_empty() {
                        batch = match store.next_pending_transcription_batch(
                            audio_stitch::DEFAULT_BATCH_MAX_DURATION_S,
                        ) {
                            Ok(items) => items,
                            Err(_) => Vec::new(),
                        };
                    }

                    if !batch.is_empty() {
                        let source_id = batch[0].source_id;
                        let max_audio_id = batch.iter().map(|j| j.audio_id).max().unwrap_or(0);
                        let manual_flush = store
                            .has_pending_flush_for_source(source_id, max_audio_id)
                            .unwrap_or(false);

                        // If we have a held tail for this source, either flush it on gap or prepend it.
                        let (tail_opt, new_jobs) = if let Some(existing) = tails.remove(&source_id) {
                            let held_ids = existing.audio_ids();
                            let fresh: Vec<PendingTranscription> = batch
                                .into_iter()
                                .filter(|j| !held_ids.contains(&j.audio_id))
                                .collect();
                            if fresh.is_empty() {
                                if !manual_flush && !existing.is_timed_out(Instant::now()) {
                                    // Still waiting for the next contiguous 10s clip or 12s timeout.
                                    let sleep_for = existing
                                        .deadline()
                                        .saturating_duration_since(Instant::now())
                                        .min(POLL_INTERVAL);
                                    tails.insert(source_id, existing);
                                    tokio::select! {
                                        _ = n.notified() => {}
                                        _ = tokio::time::sleep(sleep_for) => {}
                                    }
                                    continue;
                                }
                                (Some(existing), fresh)
                            } else if !existing.is_compatible_with(source_id, &fresh[0].started_at) {
                                // Non-contiguous gap: flush old tail first before starting the new batch.
                                let old_ids = existing.audio_ids();
                                match run_stitched_batch(
                                    Arc::clone(&store),
                                    Arc::clone(&provider),
                                    voiceprint.clone(),
                                    Some(existing),
                                    Vec::new(),
                                    true,
                                    false,
                                    ct.clone(),
                                    &mut sessions,
                                )
                                .await
                                {
                                    Ok((_, committed)) => {
                                        if committed > 0 {
                                            proc_cnt.fetch_add(committed as u64, Ordering::SeqCst);
                                            on_error(None);
                                            on_complete();
                                        }
                                    }
                                    Err((failed_ids, stage, msg)) => {
                                        if sf.load(Ordering::SeqCst) || ct.is_cancelled() {
                                            break;
                                        }
                                        if stage == "asr_unavailable" && msg.starts_with("delegate_offline:") {
                                            on_error(Some(msg));
                                            let wait = Duration::from_secs(delegate_backoff_secs);
                                            delegate_backoff_secs = (delegate_backoff_secs * 2).min(30);
                                            tokio::select! {
                                                _ = n.notified() => {}
                                                _ = tokio::time::sleep(wait) => {}
                                            }
                                            continue;
                                        }
                                        let ids = if failed_ids.is_empty() { old_ids } else { failed_ids };
                                        for id in &ids {
                                            let _ = store.mark_transcription_failure(*id, &stage);
                                        }
                                        fail_cnt.fetch_add(1, Ordering::SeqCst);
                                        on_error(Some(format!(
                                            "source_id={source_id} stage={stage}: {msg}"
                                        )));
                                    }
                                }
                                (None, fresh)
                            } else {
                                (Some(existing), fresh)
                            }
                        } else {
                            (None, batch)
                        };

                        let fallback_ids: Vec<i64> = new_jobs
                            .iter()
                            .map(|j| j.audio_id)
                            .chain(tail_opt.as_ref().into_iter().flat_map(|t| t.audio_ids()))
                            .collect();
                        let timed_out = tail_opt
                            .as_ref()
                            .is_some_and(|t| t.is_timed_out(Instant::now()));

                        let backup_tail = tail_opt.clone();
                        match run_stitched_batch(
                            Arc::clone(&store),
                            Arc::clone(&provider),
                            voiceprint.clone(),
                            tail_opt,
                            new_jobs,
                            manual_flush,
                            timed_out,
                            ct.clone(),
                            &mut sessions,
                        )
                        .await
                        {
                            Ok((next_tail, committed)) => {
                                if let Some(t) = next_tail {
                                    tails.insert(source_id, t);
                                }
                                if committed > 0 {
                                    delegate_backoff_secs = 5;
                                    proc_cnt.fetch_add(committed as u64, Ordering::SeqCst);
                                    on_error(None);
                                    on_complete();
                                }
                            }
                            Err((failed_ids, stage, msg)) => {
                                if sf.load(Ordering::SeqCst) || ct.is_cancelled() {
                                    break;
                                }
                                if stage == "asr_unavailable" && msg.starts_with("delegate_offline:") {
                                    if let Some(prev) = backup_tail {
                                        tails.insert(source_id, prev);
                                    }
                                    on_error(Some(msg));
                                    let wait = Duration::from_secs(delegate_backoff_secs);
                                    delegate_backoff_secs = (delegate_backoff_secs * 2).min(30);
                                    tokio::select! {
                                        _ = n.notified() => {}
                                        _ = tokio::time::sleep(wait) => {}
                                    }
                                    continue;
                                }
                                // Restore held tail only if none of its clips were marked failed,
                                // preventing a zombie tail from blocking later batches forever.
                                let ids = if failed_ids.is_empty() {
                                    fallback_ids
                                } else {
                                    failed_ids
                                };
                                if let Some(prev) = backup_tail {
                                    let prev_failed = prev.audio_ids().iter().any(|id| ids.contains(id));
                                    if !prev_failed {
                                        tails.insert(source_id, prev);
                                    }
                                }
                                for id in &ids {
                                    let _ = store.mark_transcription_failure(*id, &stage);
                                }
                                fail_cnt.fetch_add(1, Ordering::SeqCst);
                                on_error(Some(format!(
                                    "source_id={source_id} stage={stage}: {msg}"
                                )));
                            }
                        }
                        continue;
                    }

                    // Idle: allow provider to release model memory only when no tail is pending.
                    if tails.is_empty() {
                        let _ = provider.maybe_unload_idle();
                        tokio::select! {
                            _ = n.notified() => {}
                            _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                        }
                        continue;
                    }

                    let sleep_for = tails
                        .values()
                        .map(|t| t.deadline().saturating_duration_since(Instant::now()))
                        .min()
                        .map(|d| d.min(POLL_INTERVAL))
                        .unwrap_or(POLL_INTERVAL);
                    tokio::select! {
                        _ = n.notified() => {}
                        _ = tokio::time::sleep(sleep_for) => {}
                    }
                }
            }))
        } else {
            None
        };

        Self {
            stop_flag,
            cancel_token,
            notify,
            processed,
            failed,
            handle,
        }
    }

    pub fn notify(&self) {
        self.notify.notify_one();
    }

    pub fn processed_count(&self) -> u64 {
        self.processed.load(Ordering::SeqCst)
    }

    pub fn failed_count(&self) -> u64 {
        self.failed.load(Ordering::SeqCst)
    }

    pub fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        self.cancel_token.cancel();
        self.notify.notify_waiters();
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

impl Drop for TranscriptionWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
pub struct Recognition {
    pub utterances: Vec<AsrUtterance>,
    pub labels: Vec<Option<String>>,
    pub speaker_failed: bool,
}

fn detect(
    store: &Store,
    vp: &dyn VoiceprintProvider,
    pcm: &[u8],
    tracks: &mut Clusters,
    cancel: &AsrCancelToken,
    words: &[AsrUtterance],
) -> Option<Vec<Turn>> {
    if !vp.is_available() || cancel.is_cancelled() {
        return None;
    }
    let model = vp.model_key();
    if model.is_empty() {
        return None;
    }
    let profiles = matching_voiceprints(store, vp, &model).ok()?;
    let result = speaker::detect(pcm, vp, &profiles, tracks, cancel, words)?;
    (!cancel.is_cancelled() && model == vp.model_key()).then_some(result)
}

// A remote transcript is never resubmitted or split by character count.
// Only attribute rows whose time range belongs to one acoustic turn.
pub fn align_transcript(
    store: &Store,
    vp: &dyn VoiceprintProvider,
    pcm: &[u8],
    utterances: Vec<AsrUtterance>,
) -> Recognition {
    let turns = detect(
        store,
        vp,
        pcm,
        &mut Clusters::default(),
        &AsrCancelToken::new(),
        &utterances,
    )
    .unwrap_or_default();
    group_words(utterances, &turns, false)
}

fn group_words(rows: Vec<AsrUtterance>, turns: &[Turn], local: bool) -> Recognition {
    let mut out = Recognition::default();
    for mut row in rows {
        // A single decoder can miss the second voice entirely. Preserve the
        // actual words once, but keep a reviewable range instead of assigning
        // a word straddling the overlap to the surrounding named speaker.
        let mixed = turns.iter().find(|t| {
            t.label == speaker::OVERLAP_LABEL
                && row.start_ms < t.end_ms as u64
                && row.end_ms > t.start_ms as u64
        });
        let label = if let Some(t) = mixed {
            row.start_ms = row.start_ms.min(t.start_ms as u64);
            row.end_ms = row.end_ms.max(t.end_ms as u64);
            Some(t.label.clone())
        } else {
            speaker::closest(&row, turns.iter().map(|t| (t.start_ms, t.end_ms))).and_then(|i| {
                let t = &turns[i];
                let len = row.end_ms.saturating_sub(row.start_ms);
                let overlap = row
                    .end_ms
                    .min(t.end_ms as u64)
                    .saturating_sub(row.start_ms.max(t.start_ms as u64));
                // Long remote segments may cover multiple turns. Never assign
                // mixed text to the majority voice when word timings are absent.
                if local {
                    return Some(t.label.clone());
                }
                if len == 0 || overlap == 0 || (len > 400 && len - overlap > 200.min(len / 10)) {
                    return None;
                }
                // Even a fully covered sentence may contain a second voice.
                let mixed = turns.iter().any(|other| {
                    other.label != t.label
                        && row.start_ms < other.end_ms as u64
                        && row.end_ms > other.start_ms as u64
                });
                (!mixed).then(|| t.label.clone())
            })
        };
        out.speaker_failed |= label.is_none();
        if out.labels.last() == Some(&label) {
            let prev = out.utterances.last_mut().unwrap();
            // An entirely undecoded overlap still separates clean evidence.
            let gap = turns.iter().any(|t| {
                t.label == speaker::OVERLAP_LABEL
                    && prev.end_ms <= t.start_ms as u64
                    && t.end_ms as u64 <= row.start_ms
            });
            if !gap && (local || row.start_ms.saturating_sub(prev.end_ms) < 800) {
                prev.text.push_str(&row.text);
                prev.end_ms = prev.end_ms.max(row.end_ms);
                continue;
            }
        }
        row.text = row.text.trim_start().to_owned();
        out.utterances.push(row);
        out.labels.push(label);
    }
    out
}

// A quiet backchannel between two long turns can disappear from the
// utterance-level decoder. Only retry a separate model-detected speech island
// in a real gap, with no neighbouring words. Never submit audio remotely.
fn recover_replies(
    provider: &dyn AsrProvider,
    request: &AsrRequest,
    cancel: &AsrCancelToken,
    turns: &[Turn],
    words: &mut Vec<AsrUtterance>,
) {
    if provider.id() != "asr.local_sherpa" {
        return;
    }
    let mut budget = 2;
    for window in turns.windows(3) {
        let [before, t, after] = window else { continue };
        if !t.missed || before.end_ms + 300 > t.start_ms || t.end_ms + 300 > after.start_ms {
            continue;
        }
        let (start, end) = (t.start_ms - 210, t.end_ms + 210);
        let idx = words.partition_point(|w| w.start_ms < start as u64);
        if idx == 0
            || idx == words.len()
            || words[idx - 1].end_ms > start as u64
            || words[idx].start_ms < end as u64
        {
            continue;
        }
        if budget == 0 || cancel.is_cancelled() {
            break;
        }
        budget -= 1;
        let Some(slice) = request
            .pcm
            .get(start.saturating_mul(32)..end.saturating_mul(32))
        else {
            continue;
        };
        let part = AsrRequest {
            pcm: slice.to_vec(),
            language: request.language.clone(),
            timeout: request.timeout,
        };
        let Ok((rows, tokens)) = provider.transcribe_aligned(&part, cancel) else {
            continue;
        };
        let [r] = rows.as_slice() else { continue };
        if tokens.is_empty()
            || r.language != words[idx - 1].language
            || r.language != words[idx].language
            || !tokens.iter().any(|w| {
                w.start_ms + (start as u64) < t.end_ms as u64
                    && w.end_ms + start as u64 > t.start_ms as u64
            })
        {
            continue;
        }
        words.insert(
            idx,
            AsrUtterance {
                start_ms: t.start_ms as u64,
                end_ms: t.end_ms as u64,
                text: r.text.clone(),
                language: r.language.clone(),
            },
        );
    }
}

pub fn recognize_local(
    store: &Store,
    provider: &dyn AsrProvider,
    vp: &dyn VoiceprintProvider,
    request: AsrRequest,
) -> Result<Recognition, AsrError> {
    recognize(
        store,
        provider,
        Some(vp),
        request,
        &AsrCancelToken::new(),
        &mut Clusters::default(),
    )
}

fn recognize(
    store: &Store,
    provider: &dyn AsrProvider,
    vp: Option<&dyn VoiceprintProvider>,
    request: AsrRequest,
    cancel: &AsrCancelToken,
    tracks: &mut Clusters,
) -> Result<Recognition, AsrError> {
    let ranges = speaker::speech_ranges(&request.pcm);
    recognize_ranges(store, provider, vp, &request.pcm, &ranges, request.language, request.timeout, cancel, tracks)
}

#[allow(clippy::too_many_arguments)]
fn recognize_ranges(
    store: &Store,
    provider: &dyn AsrProvider,
    vp: Option<&dyn VoiceprintProvider>,
    pcm: &[u8],
    ranges: &[Range<usize>],
    language: Option<String>,
    timeout: Duration,
    cancel: &AsrCancelToken,
    tracks: &mut Clusters,
) -> Result<Recognition, AsrError> {
    let mut combined = Recognition::default();
    for range in ranges {
        let offset = (range.start / audio_stitch::BYTES_PER_MS) as u64;
        let part = AsrRequest {
            pcm: pcm[range.clone()].to_vec(),
            language: language.clone(),
            timeout,
        };
        let (original, mut words) = provider.transcribe_aligned(&part, cancel)?;
        if original.is_empty() {
            continue;
        }
        let mut attempt = tracks.clone();
        let turns = vp.and_then(|v| detect(store, v, &part.pcm, &mut attempt, cancel, &words));
        let mut result = match turns {
            Some(t) if !words.is_empty() => {
                recover_replies(provider, &part, cancel, &t, &mut words);
                group_words(words, &t, true)
            }
            Some(t) if t.len() == 1 => Recognition {
                labels: vec![Some(t[0].label.clone()); original.len()],
                utterances: original,
                speaker_failed: false,
            },
            Some(t) => decode_turns(provider, &part, cancel, &t).unwrap_or(Recognition {
                utterances: original,
                labels: vec![],
                speaker_failed: true,
            }),
            None => Recognition {
                utterances: original,
                labels: vec![],
                speaker_failed: vp.is_some(),
            },
        };
        if cancel.is_cancelled() {
            return Err(AsrError {
                code: crate::asr::AsrErrorCode::Cancelled,
                message: "transcription cancelled".into(),
            });
        }
        if !result.speaker_failed {
            *tracks = attempt;
        }
        for row in &mut result.utterances {
            row.start_ms += offset;
            row.end_ms += offset;
        }
        result.labels.resize(result.utterances.len(), None);
        combined.speaker_failed |= result.speaker_failed;
        combined.labels.extend(result.labels);
        combined.utterances.extend(result.utterances);
    }
    Ok(combined)
}

// Fallback for engines without complete alignment. Preserve full text when
// even one turn is undecodable or the split would skip part of the recording.
fn decode_turns(
    provider: &dyn AsrProvider,
    req: &AsrRequest,
    cancel: &AsrCancelToken,
    turns: &[Turn],
) -> Option<Recognition> {
    let mut next = 0;
    let mut out = Recognition::default();
    for t in turns {
        if t.start_ms != next || cancel.is_cancelled() {
            return None;
        }
        let part = AsrRequest {
            pcm: req.pcm.get(t.start_ms * 32..t.end_ms * 32)?.to_vec(),
            language: req.language.clone(),
            timeout: req.timeout,
        };
        let rows = provider.transcribe(&part, cancel).ok()?;
        if !rows.iter().any(|r| !r.text.trim().is_empty()) {
            return None;
        }
        for mut row in rows {
            row.start_ms += t.start_ms as u64;
            row.end_ms += t.start_ms as u64;
            out.labels.push(Some(t.label.clone()));
            out.utterances.push(row)
        }
        next = t.end_ms;
    }
    (next == req.pcm.len() / 32).then_some(out)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_stitched_batch(
    store: Arc<Store>,
    provider: Arc<dyn AsrProvider>,
    voiceprint: Option<Arc<dyn VoiceprintProvider>>,
    tail: Option<TailCarry>,
    jobs: Vec<PendingTranscription>,
    manual_flush: bool,
    timed_out: bool,
    cancel: AsrCancelToken,
    sessions: &mut Sessions,
) -> Result<(Option<TailCarry>, usize), (Vec<i64>, String, String)> {
    let mut inputs = Vec::with_capacity(jobs.len());
    for job in &jobs {
        let wav_path = resolve_safe_audio_path(&store.audio_dir, &job.audio_path)
            .ok()
            .flatten()
            .ok_or_else(|| {
                (
                    vec![job.audio_id],
                    "read_wav".to_owned(),
                    "missing or invalid audio path".to_owned(),
                )
            })?;
        let wav_bytes = tokio::fs::read(wav_path)
            .await
            .map_err(|e| (vec![job.audio_id], "read_wav".into(), e.to_string()))?;
        let pcm = decode_wav_pcm16_mono_16k(&wav_bytes)
            .map_err(|e| (vec![job.audio_id], "decode_wav".into(), e))?;
        inputs.push(ClipInput::from_job(job, pcm));
    }

    if tail.is_none() && inputs.is_empty() {
        return Ok((None, 0));
    }

    let now = Instant::now();
    let tail_last_updated = match (&tail, inputs.is_empty()) {
        (Some(t), true) => t.last_updated,
        _ => now,
    };
    let (stitched, _leftover) = StitchedBuffer::stitch(tail, inputs);
    let plan = audio_stitch::plan_stitched_work(&stitched, manual_flush, timed_out, tail_last_updated);

    if plan.process_ranges.is_empty() && plan.completed_audio_ids.is_empty() {
        return Ok((plan.hold_tail, 0));
    }

    let db = store.clone();
    let source_id = stitched.source_id;
    let base_started = stitched.base_started_at.clone();
    let last_committed_end_ms = stitched.end_ms();
    let pcm = stitched.pcm.clone();
    let ranges = plan.process_ranges;
    let ct = cancel.clone();
    let cache = std::mem::take(sessions);
    let (result, cache, update) = tokio::task::spawn_blocking(move || {
        let model = voiceprint
            .as_ref()
            .filter(|v| v.is_available())
            .map(|v| v.model_key())
            .unwrap_or_default();
        let mut tracks = audio_stitch::parse_rfc3339_ms(&base_started)
            .map(|at| cache.previous(source_id, at, &model))
            .unwrap_or_default();
        let result = if ranges.is_empty() {
            Ok(Recognition::default())
        } else {
            recognize_ranges(
                &db,
                provider.as_ref(),
                voiceprint.as_deref(),
                &pcm,
                &ranges,
                None,
                DEFAULT_ASR_TIMEOUT,
                &ct,
                &mut tracks,
            )
        };
        let update = if result
            .as_ref()
            .is_ok_and(|r| !r.speaker_failed && !r.utterances.is_empty())
        {
            last_committed_end_ms.map(|end| (end, model, tracks))
        } else {
            None
        };
        (result, cache, update)
    })
    .await
    .map_err(|e| (plan.completed_audio_ids.clone(), "asr_join".into(), e.to_string()))?;
    *sessions = cache;
    let out = result.map_err(|e| {
        (
            plan.completed_audio_ids.clone(),
            format!("asr_{:?}", e.code).to_lowercase(),
            e.message,
        )
    })?;
    if cancel.is_cancelled() {
        return Ok((plan.hold_tail, 0));
    }

    let mut stitched_utts: Vec<StitchedUtterance> = Vec::with_capacity(out.utterances.len());
    for (idx, utt) in out.utterances.into_iter().enumerate() {
        let label = out.labels.get(idx).cloned().flatten();
        if let Some(su) = stitched.build_stitched_utterance(utt, label) {
            stitched_utts.push(su);
        }
    }

    let ids = store
        .commit_stitched_recognition(
            stitched.source_id,
            &stitched_utts,
            &plan.completed_audio_ids,
            out.speaker_failed,
        )
        .map_err(|e| {
            (
                plan.completed_audio_ids.clone(),
                "commit_segment".into(),
                e.to_string(),
            )
        })?;
    if let Some((end, model, tracks)) = update.filter(|_| !ids.is_empty()) {
        sessions.save(stitched.source_id, end, model, tracks);
    }
    Ok((plan.hold_tail, plan.completed_audio_ids.len().max(usize::from(!ids.is_empty()))))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlap_preserves_only_decoded_words_and_excludes_mixed_audio_from_clean_turns() {
        let turns = [
            Turn {
                start_ms: 30,
                end_ms: 17680,
                label: "甲".into(),
                missed: false,
            },
            Turn {
                start_ms: 7860,
                end_ms: 8299,
                label: speaker::OVERLAP_LABEL.into(),
                missed: false,
            },
        ];
        let word = |start_ms, end_ms, text: &str| AsrUtterance {
            start_ms,
            end_ms,
            text: text.into(),
            language: None,
        };
        let left = word(6000, 7500, "before");
        let right = word(8400, 9200, "after");
        let r = group_words(
            vec![
                left.clone(),
                word(7560, 7940, "this"),
                word(7950, 8120, " year."),
                right.clone(),
            ],
            &turns,
            true,
        );
        assert_eq!(
            r.labels,
            [
                Some("甲".into()),
                Some(speaker::OVERLAP_LABEL.into()),
                Some("甲".into())
            ]
        );
        assert_eq!(r.utterances[1], word(7560, 8299, "this year."));
        let silent = group_words(vec![left.clone(), right.clone()], &turns, true);
        assert_eq!(silent.utterances, [left, right]);
    }

    #[test]
    fn a_coarse_remote_sentence_with_a_nested_reply_cannot_claim_a_name() {
        let turns = [
            Turn {
                start_ms: 100,
                end_ms: 4900,
                label: "甲".into(),
                missed: false,
            },
            Turn {
                start_ms: 2100,
                end_ms: 2900,
                label: "说话人 1".into(),
                missed: false,
            },
        ];
        let sentence = |start_ms, end_ms| AsrUtterance {
            start_ms,
            end_ms,
            text: "我来负责".into(),
            language: None,
        };
        for row in [
            sentence(100, 4900),
            sentence(5000, 5100),
            sentence(2080, 2240),
        ] {
            let r = group_words(vec![row], &turns, false);
            assert_eq!(r.labels, vec![None]);
            assert_eq!(r.utterances[0].text, "我来负责");
        }
        assert_eq!(
            group_words(vec![sentence(500, 2000)], &turns, false).labels,
            vec![Some("甲".into())]
        );
    }

    struct CountingAsr {
        calls: std::sync::Mutex<Vec<usize>>,
    }

    impl AsrProvider for CountingAsr {
        fn id(&self) -> &'static str {
            "asr.mock_stitch"
        }
        fn is_loaded(&self) -> bool {
            true
        }
        fn load(&self) -> Result<(), AsrError> {
            Ok(())
        }
        fn unload(&self) {}
        fn transcribe(
            &self,
            req: &AsrRequest,
            _cancel: &AsrCancelToken,
        ) -> Result<Vec<AsrUtterance>, AsrError> {
            self.calls.lock().unwrap().push(req.pcm.len());
            let dur_ms = (req.pcm.len() / audio_stitch::BYTES_PER_MS) as u64;
            Ok(vec![AsrUtterance {
                start_ms: 0,
                end_ms: dur_ms,
                text: "跨切片完整句子测试".into(),
                language: Some("zh".into()),
            }])
        }
    }

    struct MockVp {
        seen_lens: std::sync::Mutex<Vec<usize>>,
    }

    impl VoiceprintProvider for MockVp {
        fn name(&self) -> &str {
            "mock_vp"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn is_loaded(&self) -> bool {
            true
        }
        fn unload(&self) {}
        fn asset_bytes(&self) -> u64 {
            0
        }
        fn enroll_pcm(&self, pcm_s16le: &[u8]) -> Result<Vec<f32>, String> {
            self.seen_lens.lock().unwrap().push(pcm_s16le.len());
            Ok(vec![1.0, 0.0, 0.0])
        }
        fn identify_pcm(
            &self,
            _pcm_s16le: &[u8],
            _profiles: &[(String, Vec<f32>)],
        ) -> Result<Option<(String, f32)>, String> {
            Ok(Some(("小王".into(), 0.99)))
        }
    }

    fn tone_pcm(amp: i16, ms: usize) -> Vec<u8> {
        amp.to_le_bytes().repeat(ms * 16)
    }

    #[tokio::test]
    async fn stitched_worker_commits_spanned_segment_and_voice_history_reads_full_pcm() {
        let dir = std::env::temp_dir().join(format!(
            "memobaton-stitch-worker-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Store::open(&dir, false).unwrap());

        let base = chrono::DateTime::parse_from_rfc3339("2026-06-01T10:00:00+00:00")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let p1 = tone_pcm(1200, 10_000);
        let mut p2 = tone_pcm(1500, 5_000);
        p2.extend(tone_pcm(0, 5_000));

        let f1 = "clip1.wav";
        let f2 = "clip2.wav";
        crate::audio::write_wav_synced(&store.audio_dir.join(f1), &p1).unwrap();
        crate::audio::write_wav_synced(&store.audio_dir.join(f2), &p2).unwrap();

        let a1 = match store
            .commit_recording("dev-a", "000000000000000000000001", "d1", f1, base, &p1)
            .unwrap()
        {
            crate::store::SaveRecordingOutcome::Saved { audio_id } => audio_id,
            other => panic!("unexpected outcome: {other:?}"),
        };
        let a2 = match store
            .commit_recording(
                "dev-a",
                "000000000000000000000002",
                "d2",
                f2,
                base + chrono::Duration::seconds(10),
                &p2,
            )
            .unwrap()
        {
            crate::store::SaveRecordingOutcome::Saved { audio_id } => audio_id,
            other => panic!("unexpected outcome: {other:?}"),
        };

        let asr = Arc::new(CountingAsr {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let cancel = AsrCancelToken::new();
        let mut sessions = Sessions::default();

        // Step 1: Process only clip 1 -> active tail held, zero ASR calls, clip 1 stays queued.
        let batch1 = store
            .next_pending_transcription_batch(audio_stitch::DEFAULT_BATCH_MAX_DURATION_S)
            .unwrap();
        assert_eq!(batch1.len(), 2);
        let (tail1, committed1) = run_stitched_batch(
            Arc::clone(&store),
            Arc::clone(&asr) as Arc<dyn AsrProvider>,
            None,
            None,
            vec![batch1[0].clone()],
            false,
            false,
            cancel.clone(),
            &mut sessions,
        )
        .await
        .unwrap();
        assert_eq!(committed1, 0);
        assert!(asr.calls.lock().unwrap().is_empty());
        let tail1 = tail1.expect("clip 1 tail should be held");

        // Step 2: Clip 2 arrives -> single ASR call over intact 15s speech, 2 spans committed.
        let (tail2, committed2) = run_stitched_batch(
            Arc::clone(&store),
            Arc::clone(&asr) as Arc<dyn AsrProvider>,
            None,
            Some(tail1),
            vec![batch1[1].clone()],
            false,
            false,
            cancel,
            &mut sessions,
        )
        .await
        .unwrap();
        assert!(tail2.is_none());
        assert_eq!(committed2, 2);
        assert_eq!(asr.calls.lock().unwrap().len(), 1);
        assert!(asr.calls.lock().unwrap()[0] >= 15_000 * audio_stitch::BYTES_PER_MS);

        // Verify queue drained completely.
        assert!(store.next_pending_transcription().unwrap().is_none());

        // Verify segment, primary audio_id, spans, and contiguous read_segment_audio_pcm.
        let (segs, _) = store.list_segments(10, 0, None).unwrap();
        assert_eq!(segs.len(), 1);
        let seg = &segs[0];
        assert_eq!(seg.audio_id, Some(a1));

        let spans = store.segment_audio_spans(seg.id).unwrap();
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].audio_id, a1);
        assert_eq!(spans[0].seq, 0);
        assert_eq!(spans[0].offset_ms, 0);
        assert_eq!(spans[0].duration_ms, 10_000);
        assert_eq!(spans[1].audio_id, a2);
        assert_eq!(spans[1].seq, 1);
        assert_eq!(spans[1].offset_ms, 0);
        assert!(spans[1].duration_ms >= 5_000);

        let expected_len = (spans[0].duration_ms + spans[1].duration_ms) as usize
            * audio_stitch::BYTES_PER_MS;
        let stitched_pcm = store.read_segment_audio_pcm(seg.id).unwrap().unwrap();
        assert_eq!(stitched_pcm.len(), expected_len);
        assert_eq!(&stitched_pcm[..p1.len()], &p1[..]);
        let tail_len = spans[1].duration_ms as usize * audio_stitch::BYTES_PER_MS;
        assert_eq!(&stitched_pcm[p1.len()..], &p2[..tail_len]);

        // Verify spanned_audio_ids_for_segments returns both clips.
        let spanned_map = store.spanned_audio_ids_for_segments(&[seg.id]).unwrap();
        assert_eq!(spanned_map.get(&seg.id), Some(&vec![a1, a2]));

        // Verify voice_history::rematch reads the stitched multi-clip PCM buffer.
        store
            .with_conn_mut(|db| {
                db.execute(
                    "UPDATE segments SET speaker_label = '说话人 1' WHERE id = ?1",
                    [seg.id],
                )?;
                db.execute(
                    "INSERT INTO voiceprint_profiles(id, label, provider, embedding_json, created_at, updated_at)
                     VALUES ('vp1', '小王', 'mock_vp', '[1.0,0.0,0.0]', '2026-06-01T00:00:00+00:00', '2026-06-01T00:00:00+00:00')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        let vp = MockVp {
            seen_lens: std::sync::Mutex::new(Vec::new()),
        };
        let batch = crate::store::voice_history::rematch(&store, &vp, None).unwrap();
        assert_eq!(batch.matched, 1);
        assert_eq!(
            store.get_segment_by_id(seg.id).unwrap().unwrap().speaker_label.as_deref(),
            Some("小王")
        );
        assert!(vp
            .seen_lens
            .lock()
            .unwrap()
            .iter()
            .any(|&len| len == expected_len));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
