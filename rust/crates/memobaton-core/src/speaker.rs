//! Per-turn speech attribution. Anonymous vectors belong to one continuous
//! source session in a live worker, never to the profile or memory tables.
use crate::asr::AsrCancelToken;
use crate::ops::VoiceprintProvider;
use crate::voiceprint_ffi::{
    cosine_similarity as similarity, normalize_l2, DEFAULT_MATCH_THRESHOLD,
};
use std::collections::VecDeque;

#[path = "speech_ranges.rs"]
mod speech_ranges;
pub(crate) fn speech_ranges(pcm: &[u8]) -> Vec<std::ops::Range<usize>> {
    speech_ranges::ranges(pcm)
}

pub(crate) const OVERLAP_LABEL: &str = "说话人待确认（重叠）";
const FRAME: usize = 640; // 20 ms, mono 16 kHz PCM16
const WINDOW: usize = 75; // 1.5 s, every 0.5 s
const HOP: usize = 25;
const MIN_TURN: usize = 30;
const IDENTITY_MARGIN: f32 = 0.04;
const TURN_SCORE_TOLERANCE: f32 = 0.08;
// Require stronger evidence for a boundary than for continuity. A weak
// match between short windows alone is not enough to name a speaker.
const CHANGE_THRESHOLD: f32 = 0.36;

#[derive(Clone, Default)]
pub(crate) struct Clusters {
    tracks: VecDeque<(usize, Vec<f32>)>,
    next: usize,
}

#[derive(Default)]
pub(crate) struct Sessions(VecDeque<(i64, i64, String, Clusters)>);
impl Sessions {
    pub fn previous(&self, source: i64, start: i64, model: &str) -> Clusters {
        self.0
            .iter()
            .find(|(s, end, m, _)| {
                *s == source && m == model && (-1000..=60000).contains(&start.saturating_sub(*end))
            })
            .map(|v| v.3.clone())
            .unwrap_or_default()
    }
    pub fn save(&mut self, source: i64, end: i64, model: String, tracks: Clusters) {
        // Delayed offline uploads must not rewind the live speaker cache.
        if self.0.iter().any(|v| v.0 == source && v.1 > end) {
            return;
        }
        self.0.retain(|v| v.0 != source);
        self.0.push_front((source, end, model, tracks));
        self.0.truncate(32);
    }
}

#[derive(Debug)]
pub(crate) struct Turn {
    pub start_ms: usize,
    pub end_ms: usize,
    pub label: String,
    pub missed: bool,
}

fn best_match<'a, T>(
    v: &[f32],
    candidates: impl Iterator<Item = (T, &'a [f32])>,
    threshold: f32,
    margin: f32,
) -> Option<T> {
    let (mut first, mut second, mut winner) = (-1.0, -1.0, None);
    for (key, center) in candidates {
        if v.is_empty() || v.len() != center.len() {
            continue;
        }
        let score = similarity(v, center);
        if score > first {
            second = first;
            first = score;
            winner = Some(key);
        } else if score > second {
            second = score;
        }
    }
    winner.filter(|_| first >= threshold && first - second >= margin)
}

pub(crate) fn identify(
    v: &[f32],
    profiles: &[(String, Vec<f32>)],
    cutoff: f32,
) -> Option<(String, f32)> {
    let mut scores = std::collections::HashMap::<&str, f32>::new();
    for (name, vector) in profiles {
        if vector.len() != v.len() {
            continue;
        }
        let score = similarity(v, vector);
        scores
            .entry(name)
            .and_modify(|s| *s = s.max(score))
            .or_insert(score);
    }
    let (&name, &score) = scores.iter().max_by(|a, b| a.1.total_cmp(b.1))?;
    (score >= cutoff
        && scores
            .iter()
            .all(|(&other, &s)| name == other || score - s >= IDENTITY_MARGIN))
    .then(|| (name.to_owned(), score))
}

impl Clusters {
    fn assign(&mut self, v: Vec<f32>, profiles: &[(String, Vec<f32>)]) -> String {
        if let Some((name, _)) = identify(&v, profiles, DEFAULT_MATCH_THRESHOLD) {
            return name;
        }
        // Only distinct non-overlapping turns may use the continuity cutoff.
        let slot = best_match(
            &v,
            self.tracks
                .iter()
                .enumerate()
                .map(|(i, (_, c))| (i, c.as_slice())),
            0.50,
            0.06,
        );
        let (number, center) = if let Some((n, old)) = slot.and_then(|i| self.tracks.remove(i)) {
            (
                n,
                normalize_l2(
                    old.iter()
                        .zip(v)
                        .map(|(a, b)| 0.75 * a + 0.25 * b)
                        .collect(),
                ),
            )
        } else {
            self.next += 1;
            (self.next, v)
        };
        self.tracks.push_front((number, center));
        self.tracks.truncate(12);
        format!("说话人 {number}")
    }
}

fn rms(pcm: &[u8]) -> f32 {
    let power = pcm
        .chunks_exact(2)
        .map(|p| (i16::from_le_bytes([p[0], p[1]]) as f32 / 32768.).powi(2))
        .sum::<f32>();
    (power / (pcm.len() / 2).max(1) as f32).sqrt()
}

fn embed(
    provider: &dyn VoiceprintProvider,
    pcm: &[u8],
    cancel: &AsrCancelToken,
) -> Option<Vec<f32>> {
    if cancel.is_cancelled() {
        return None;
    }
    let v = normalize_l2(provider.enroll_pcm(pcm).ok()?);
    (v.iter().all(|x| x.is_finite()) && v.iter().any(|x| x.abs() > 1e-7)).then_some(v)
}

// A sliding window containing both speakers is not a new person. Compare
// disjoint windows on either side, then snap changes to nearby speech gaps.
fn cuts(
    pcm: &[u8],
    provider: &dyn VoiceprintProvider,
    cancel: &AsrCancelToken,
) -> Option<Vec<usize>> {
    let energy = pcm.chunks(FRAME).map(rms).collect::<Vec<_>>();
    let peak = energy.iter().copied().fold(0f32, f32::max);
    if peak < 0.0015 || energy.len() < MIN_TURN {
        return None;
    }
    let threshold = (rms(pcm) * 0.3).clamp(0.001, 0.008);
    let n = energy.len();
    let mut candidates = Vec::new();
    let mut windows: VecDeque<(usize, Vec<f32>)> = VecDeque::new();
    // Short clips still need two independent observations. Never split by
    // the number of profiles, words or scheduled recording slices.
    let span = WINDOW.min(n / 2);
    let step = HOP.min(span / 3);
    if span >= MIN_TURN {
        for start in (0..=n - span).step_by(step) {
            let clip = &pcm[start * FRAME..((start + span) * FRAME).min(pcm.len())];
            if rms(clip) < 0.001 {
                continue;
            }
            let v = embed(provider, clip, cancel)?;
            if let Some((left, previous)) = windows.iter().find(|(left, _)| *left + span <= start) {
                let score = similarity(previous, &v);
                if score < CHANGE_THRESHOLD {
                    candidates.push((score, (left + span + start) / 2));
                }
            }
            windows.push_front((start, v));
            windows.truncate(span / step + 2);
        }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut points = vec![0, n];
    for (_, at) in candidates {
        if points.iter().any(|x| x.abs_diff(at) < span) {
            continue;
        }
        let boundary = (at - step..=at + step).min_by_key(|&i| {
            let local = energy[i - 2..i + 3].iter().sum::<f32>() / 5.;
            ((local / threshold).min(1.) * 25.) as usize + i.abs_diff(at)
        })?;
        if points.iter().all(|x| x.abs_diff(boundary) >= MIN_TURN) {
            points.push(boundary);
        }
    }
    // A real pause can hide a change between acoustically similar voices.
    // Treat it as an opportunity to compare clean turns, not as proof that
    // they differ. Avoid producing fragments shorter than one full window.
    let mut quiet = 0;
    for (i, level) in energy.iter().enumerate() {
        if *level < threshold {
            quiet += 1;
            continue;
        }
        if quiet >= 15 {
            let at = i - quiet / 2;
            if points.iter().all(|x| x.abs_diff(at) >= WINDOW) {
                points.push(at);
            }
        }
        quiet = 0;
    }
    points.sort_unstable();
    Some(points)
}

pub(crate) fn closest(
    word: &crate::asr::AsrUtterance,
    turns: impl Iterator<Item = (usize, usize)>,
) -> Option<usize> {
    turns
        .enumerate()
        .max_by_key(|(i, (a, b))| {
            let overlap = word.end_ms.min(*b as u64) as i128 - word.start_ms.max(*a as u64) as i128;
            // A sustained track can completely contain a brief response. Give
            // the more specific track priority if it covers the word center.
            let mid = word
                .start_ms
                .saturating_add(word.end_ms.saturating_sub(word.start_ms) / 2);
            let inside = (*a as u64..*b as u64).contains(&mid);
            (
                inside,
                if inside {
                    std::cmp::Reverse(b.saturating_sub(*a))
                } else {
                    std::cmp::Reverse(0)
                },
                overlap,
                std::cmp::Reverse(*i),
            )
        })
        .map(|(i, _)| i)
}

type Span = (usize, usize, i32);
fn label_spans(
    mut spans: Vec<Span>,
    pcm: &[u8],
    provider: &dyn VoiceprintProvider,
    profiles: &[(String, Vec<f32>)],
    clusters: &mut Clusters,
    cancel: &AsrCancelToken,
    words: &[crate::asr::AsrUtterance],
) -> Option<Vec<Turn>> {
    if spans.is_empty() || spans.iter().any(|&(a, b, _)| a >= b || b > pcm.len() / 32) {
        return None;
    }
    // Excluding mixed samples below requires chronological intervals.
    spans.sort_unstable();
    // For a fully nested reply, finish the last word group at nearby
    // sentence punctuation. Never extend past a gap or another short turn.
    let mut aligned = spans.clone();
    for (a, b, id) in &mut aligned {
        if *b - *a > 1500
            || !spans
                .iter()
                .any(|&(c, d, other)| other != *id && c < *a && d > *b)
        {
            continue;
        }
        let mut end = *b as u64;
        for w in words.iter().filter(|w| w.end_ms > *b as u64) {
            if w.start_ms > end + 100 || w.end_ms > *b as u64 + 450 {
                break;
            }
            end = w.end_ms;
            if w.text
                .trim_end()
                .ends_with(['.', '?', '!', '。', '？', '！'])
            {
                if !spans.iter().any(|&(c, _, _)| c >= *b && c < end as usize) {
                    *b = end as usize;
                }
                break;
            }
        }
    }
    let mut ids = Vec::new();
    let mut bounds = Vec::new();
    for word in words {
        let i = closest(word, aligned.iter().map(|&(a, b, _)| (a, b)))?;
        let id = spans[i].2;
        if let Some(pos) = ids.iter().position(|s| *s == id) {
            let bound: &mut (u64, u64) = &mut bounds[pos];
            bound.1 = bound.1.max(word.end_ms);
        } else {
            ids.push(id);
            bounds.push((word.start_ms, word.end_ms))
        }
    }
    if ids.is_empty() || ids.len() > 120 {
        return None;
    }
    let mut vectors = Vec::new();
    for &id in &ids {
        // Never train the voice center with mixed samples. Retain original
        // intervals for token alignment and exclude unattributed background.
        let mut voice = Vec::new();
        for &(a, b, who) in &spans {
            if who != id {
                continue;
            }
            let mut cursor = a;
            for &(c, d, other) in &spans {
                if other == id || d <= cursor || c >= b {
                    continue;
                }
                if c >= cursor + 250 {
                    voice.extend_from_slice(&pcm[cursor * 32..c * 32])
                }
                cursor = cursor.max(d);
            }
            if b >= cursor + 250 {
                voice.extend_from_slice(&pcm[cursor * 32..b * 32])
            }
            if voice.len() >= 20 * 32000 {
                break;
            }
        }
        if voice.len() < MIN_TURN * FRAME {
            // Short or overlapped speech is not enrollment evidence. Keep the anonymous
            // turn locally without learning a voice from mixed audio.
            vectors.push(Vec::new());
            continue;
        }
        voice.truncate(20 * 32000);
        vectors.push(embed(provider, &voice, cancel)?);
    }
    let names = label_groups(&ids, &spans, &vectors, &bounds, clusters, profiles);
    Some(
        aligned
            .iter()
            .enumerate()
            .filter_map(|(index, &(a, b, id))| {
                let i = ids.iter().position(|s| *s == id);
                // Use the acoustic bounds, before punctuation extension. The
                // inner interval is simultaneous activity, even above 600 ms
                // or when the decoder assigned every word to the main track.
                let end = spans[index].1;
                let brief = end - a < MIN_TURN * 20;
                let nested = spans
                    .iter()
                    .any(|&(c, d, other)| other != id && c <= a && end <= d);
                let mixed = nested
                    || (brief
                        && spans
                            .iter()
                            .any(|&(c, d, other)| other != id && c < end && d > a));
                if i.is_none() && !brief && !mixed {
                    return None;
                }
                let label = if mixed {
                    OVERLAP_LABEL.to_owned()
                } else if brief {
                    "说话人待确认（短回应）".to_owned()
                } else {
                    names[i?].clone()
                };
                Some(Turn {
                    start_ms: a,
                    end_ms: b,
                    label,
                    missed: i.is_none() && !mixed,
                })
            })
            .collect(),
    )
}

fn label_groups(
    ids: &[i32],
    spans: &[Span],
    vectors: &[Vec<f32>],
    bounds: &[(u64, u64)],
    clusters: &mut Clusters,
    profiles: &[(String, Vec<f32>)],
) -> Vec<String> {
    // A segmentation interval is a hypothesis, not an identity. Match each
    // clean turn first. Pool strong returns only after the per-turn decisions
    // agree. Distinct voices can both exceed the named-profile threshold.
    let mut anchors: Vec<usize> = Vec::new();
    let mut groups: Vec<usize> = Vec::new();
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let matches: Vec<_> = vectors
        .iter()
        .map(|v| identify(v, profiles, DEFAULT_MATCH_THRESHOLD))
        .collect();
    for (i, v) in vectors.iter().enumerate() {
        let same_name = |j: usize| match (&matches[i], &matches[j]) {
            (Some((left, x)), Some((right, y))) => {
                left == right && (x - y).abs() <= TURN_SCORE_TOLERANCE
            }
            (None, None) => true,
            _ => false,
        };
        let group = best_match(
            v,
            anchors.iter().enumerate().filter_map(|(k, &j)| {
                (same_name(j)
                    && ranges[k].1 <= bounds[i].0
                    && !spans.iter().any(|&(a, b, id)| {
                        id == ids[i]
                            && spans
                                .iter()
                                .any(|&(c, d, who)| who == ids[j] && a < d && c < b)
                    }))
                .then_some((k, vectors[j].as_slice()))
            }),
            0.80,
            IDENTITY_MARGIN,
        );
        if let Some(k) = group {
            groups.push(k);
            ranges[k].1 = bounds[i].1;
        } else {
            groups.push(anchors.len());
            anchors.push(i);
            ranges.push(bounds[i]);
        }
    }
    let mapped: Vec<_> = spans
        .iter()
        .filter_map(|&(a, b, id)| {
            let i = ids.iter().position(|&j| j == id)?;
            Some((a, b, ids[anchors[groups[i]]]))
        })
        .collect();
    let names = label_distinct(
        &anchors.iter().map(|&j| ids[j]).collect::<Vec<_>>(),
        &mapped,
        &anchors
            .iter()
            .map(|&j| vectors[j].clone())
            .collect::<Vec<_>>(),
        &ranges,
        clusters,
        profiles,
    );
    groups.into_iter().map(|k| names[k].clone()).collect()
}

fn label_distinct(
    ids: &[i32],
    spans: &[Span],
    vectors: &[Vec<f32>],
    bounds: &[(u64, u64)],
    clusters: &mut Clusters,
    profiles: &[(String, Vec<f32>)],
) -> Vec<String> {
    let matches: Vec<_> = vectors
        .iter()
        .map(|v| identify(v, profiles, DEFAULT_MATCH_THRESHOLD))
        .collect();
    let mut names: Vec<_> = matches
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let (name, score) = item.as_ref()?;
            let unique = matches.iter().enumerate().all(|(j, m)| {
                i == j
                    || m.as_ref()
                        .is_none_or(|(other, s)| other != name || score - s >= IDENTITY_MARGIN)
            });
            unique.then(|| name.clone())
        })
        .collect();

    // Local speaker IDs from the same inference cannot steal one another's
    // cross-slice tracks. Resolve strongest prior affinity first.
    let prior = clusters.tracks.clone();
    let mut candidates: Vec<_> = vectors
        .iter()
        .map(|v| best_match(v, prior.iter().map(|(n, c)| (*n, c.as_slice())), 0.50, 0.06))
        .collect();
    let mut claims: Vec<_> = matches.iter().flatten().map(|m| m.0.clone()).collect();
    for (n, old) in &prior {
        let Some(best) = vectors
            .iter()
            .enumerate()
            .filter(|(i, _)| candidates[*i] == Some(*n))
            .max_by(|a, b| similarity(old, a.1).total_cmp(&similarity(old, b.1)))
            .map(|(i, _)| i)
        else {
            continue;
        };
        for (i, slot) in candidates.iter_mut().enumerate() {
            if i != best && *slot == Some(*n) {
                *slot = None
            }
        }
        let v = &vectors[best];
        if names[best].is_none() && similarity(old, v) >= 0.66 {
            let pooled = normalize_l2(old.iter().zip(v).map(|(a, b)| a + b).collect());
            if let Some((name, _)) = identify(&pooled, profiles, DEFAULT_MATCH_THRESHOLD) {
                if !claims.contains(&name)
                    && [old, v].iter().all(|part| {
                        identify(
                            part,
                            profiles,
                            DEFAULT_MATCH_THRESHOLD - TURN_SCORE_TOLERANCE,
                        )
                        .is_some_and(|m| m.0 == name)
                    })
                {
                    claims.push(name.clone());
                    names[best] = Some(name);
                }
            }
        }
    }
    // A brief return may reuse a longer anonymous voice only when acoustic
    // evidence is unique, with no overlap or competing named speaker.
    let mut aliases = vec![None; ids.len()];
    for (i, v) in vectors.iter().enumerate() {
        if names[i].is_some() || candidates[i].is_some() || bounds[i].1 - bounds[i].0 >= 1500 {
            continue;
        }
        let Some(j) = best_match(
            v,
            vectors
                .iter()
                .enumerate()
                .filter(|(j, _)| i != *j)
                .map(|(j, v)| (j, v.as_slice())),
            0.50,
            0.06,
        ) else {
            continue;
        };
        if names[j].is_some() || bounds[j].1 - bounds[j].0 < 1500 {
            continue;
        }
        if spans.iter().any(|&(a, b, s)| {
            s == ids[i] && spans.iter().any(|&(c, d, t)| t == ids[j] && a < d && c < b)
        }) {
            continue;
        }
        aliases[i] = Some(j);
    }
    for (i, slot) in candidates.iter().enumerate() {
        if names[i].is_some() || aliases[i].is_some() {
            continue;
        }
        let mut center = vectors[i].clone();
        let number = if let Some(n) = slot {
            if let Some(pos) = clusters.tracks.iter().position(|(x, _)| x == n) {
                let (_, prev) = clusters.tracks.remove(pos).unwrap();
                center = normalize_l2(
                    prev.iter()
                        .zip(center)
                        .map(|(a, b)| 0.75 * a + 0.25 * b)
                        .collect(),
                );
            }
            *n
        } else {
            clusters.next += 1;
            clusters.next
        };
        if !center.is_empty() {
            clusters.tracks.push_front((number, center));
        }
        names[i] = Some(format!("说话人 {number}"));
    }
    clusters.tracks.truncate(12);
    (0..ids.len())
        .map(|i| names[aliases[i].unwrap_or(i)].clone().unwrap())
        .collect()
}

pub(crate) fn detect(
    pcm: &[u8],
    provider: &dyn VoiceprintProvider,
    profiles: &[(String, Vec<f32>)],
    clusters: &mut Clusters,
    cancel: &AsrCancelToken,
    words: &[crate::asr::AsrUtterance],
) -> Option<Vec<Turn>> {
    if !provider.is_available() {
        return None;
    }
    if !words.is_empty() && !cancel.is_cancelled() {
        if let Some(turns) = provider
            .diarize(pcm)
            .and_then(|spans| label_spans(spans, pcm, provider, profiles, clusters, cancel, words))
        {
            return Some(turns);
        }
    }
    let points = cuts(pcm, provider, cancel)?;
    let mut turns: Vec<Turn> = Vec::new();
    if !profiles.is_empty() && !words.is_empty() && points.len() > 2 {
        let spans = points
            .windows(2)
            .enumerate()
            .map(|(i, p)| (p[0] * 20, (p[1] * 20).min(pcm.len() / 32), i as i32))
            .collect();
        turns = label_spans(spans, pcm, provider, profiles, clusters, cancel, words)?;
    } else {
        for pair in points.windows(2) {
            let (a, b) = (pair[0] * FRAME, (pair[1] * FRAME).min(pcm.len()));
            let v = embed(provider, &pcm[a..b], cancel)?;
            let label = clusters.assign(v, profiles);
            if let Some(last) = turns.last_mut().filter(|t| t.label == label) {
                last.end_ms = b / 32;
            } else {
                turns.push(Turn {
                    start_ms: a / 32,
                    end_ms: b / 32,
                    label,
                    missed: false,
                });
            }
        }
    }
    // Sliding windows are only accurate to half a hop. If the boundary
    // grazes a final token, prefer its sentence end before a speech gap.
    for i in 1..turns.len() {
        let cut = turns[i].start_ms as u64;
        if let Some(pair) = words.windows(2).find(|pair| {
            let w = &pair[0];
            w.text
                .trim_end()
                .ends_with(['.', '?', '!', '。', '？', '！'])
                && w.end_ms > cut
                && w.end_ms - cut <= 250
                && pair[1].start_ms.saturating_sub(w.end_ms) >= 250
                && w.end_ms < turns[i].end_ms as u64
        }) {
            turns[i - 1].end_ms = pair[0].end_ms as usize;
            turns[i].start_ms = pair[0].end_ms as usize;
        }
    }
    Some(turns)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_with_no_independent_embedding_cannot_become_a_historical_voice_candidate() {
        let word = |start_ms, end_ms| crate::asr::AsrUtterance {
            start_ms,
            end_ms,
            text: "词".into(),
            language: None,
        };
        for end in [639, 926] {
            for words in [vec![word(30, 160)], vec![word(30, 160), word(210, 420)]] {
                let mut tracks = Clusters::default();
                let turns = label_spans(
                    vec![(200, end, 1), (0, 1000, 0)],
                    &vec![0; 32000],
                    &crate::ops::UninstalledVoiceprintProvider,
                    &[],
                    &mut tracks,
                    &AsrCancelToken::new(),
                    &words,
                )
                .unwrap();
                assert_eq!(turns[1].label, OVERLAP_LABEL);
                assert!(!turns[1].missed);
                assert!(tracks.tracks.is_empty());
            }
        }
    }

    #[test]
    fn nested_reply_is_anonymous_and_never_trains_a_mixed_center() {
        let word = crate::asr::AsrUtterance {
            start_ms: 4080,
            end_ms: 4280,
            text: "好的".into(),
            language: None,
        };
        let spans = [(31, 7470, 1), (4115, 4840, 2)];
        assert_eq!(
            closest(&word, spans.iter().map(|&(a, b, _)| (a, b))),
            Some(1)
        );
        let mut clusters = Clusters::default();
        let names = label_groups(
            &[1, 2],
            &spans,
            &[vec![1., 0.], vec![]],
            &[(180, 7440), (4080, 4920)],
            &mut clusters,
            &[("A".into(), vec![1., 0.])],
        );
        assert_eq!(names, ["A", "说话人 1"]);
        assert!(clusters.tracks.is_empty());
    }

    #[test]
    fn anonymous_tracks_continue_only_for_same_source_model_and_session() {
        let a = vec![1., 0.];
        let b = vec![0., 1.];
        let mut session = Clusters::default();
        assert_eq!(session.assign(a.clone(), &[]), "说话人 1");
        assert_eq!(session.assign(b.clone(), &[]), "说话人 2");
        let mut cache = Sessions::default();
        cache.save(1, 3000, "model".into(), session);
        cache.save(1, 1000, "model".into(), Clusters::default());
        let mut same = cache.previous(1, 3200, "model");
        assert_eq!(same.assign(b.clone(), &[]), "说话人 2");
        assert_eq!(same.assign(a, &[]), "说话人 1");
        for (src, time, key) in [
            (2, 3200, "model"),
            (1, 65000, "model"),
            (1, 3200, "other"),
            (1, 0, "model"),
        ] {
            assert_eq!(
                cache.previous(src, time, key).assign(b.clone(), &[]),
                "说话人 1"
            );
        }
    }

    #[test]
    fn near_tie_and_incompatible_vectors_must_not_claim_an_identity() {
        let mut c = Clusters::default();
        let profiles = vec![("A".into(), vec![1., 0.]), ("B".into(), vec![1., 0.01])];
        assert_eq!(c.assign(vec![1., 0.], &profiles), "说话人 1");
        assert_eq!(c.assign(vec![1., 0., 0.], &profiles), "说话人 2");
        assert_eq!(c.assign(vec![1., 0.], &profiles[..1]), "A");
        assert_eq!(c.assign(vec![0., 1.], &profiles[..1]), "说话人 3");
    }

    #[test]
    fn compare_repeated_turns_before_pooling_or_naming() {
        let a = vec![1., 0., 0.];
        let b = vec![0., 0., 1.];
        let c = vec![0.7, 0.7141428, 0.];
        let names = |profiles: &[(String, Vec<f32>)]| {
            label_groups(
                &[0, 1, 2, 3, 4, 5],
                &[
                    (0, 2000, 0),
                    (2300, 4300, 1),
                    (4600, 6600, 2),
                    (6900, 8900, 3),
                    (9200, 11200, 4),
                    (11500, 13500, 5),
                ],
                &[
                    a.clone(),
                    b.clone(),
                    a.clone(),
                    c.clone(),
                    b.clone(),
                    a.clone(),
                ],
                &[
                    (0, 2000),
                    (2300, 4300),
                    (4600, 6600),
                    (6900, 8900),
                    (9200, 11200),
                    (11500, 13500),
                ],
                &mut Clusters::default(),
                profiles,
            )
        };
        let profiles = vec![
            ("甲".into(), a.clone()),
            ("乙".into(), b.clone()),
            ("丙".into(), c.clone()),
        ];
        assert_eq!(names(&profiles), ["甲", "乙", "甲", "丙", "乙", "甲"]);
        assert_eq!(
            names(&profiles[..1]),
            ["甲", "说话人 1", "甲", "说话人 2", "说话人 1", "甲"]
        );
        assert_eq!(
            names(&[]),
            [
                "说话人 1",
                "说话人 2",
                "说话人 1",
                "说话人 3",
                "说话人 2",
                "说话人 1"
            ]
        );
    }

    #[test]
    fn samples_compete_by_person_and_simultaneous_claims_require_margin() {
        let profiles = vec![
            ("甲".to_owned(), vec![1., 0.]),
            ("甲".to_owned(), vec![1., 0.01]),
        ];
        assert_eq!(identify(&[1., 0.], &profiles, 0.65).unwrap().0, "甲");
        let run = |b| {
            label_groups(
                &[7, 8],
                &[(0, 2200, 7), (2200, 4300, 8)],
                &[vec![0.8, 0.6], b],
                &[(0, 2000), (2200, 4200)],
                &mut Clusters::default(),
                &profiles,
            )
        };
        assert_eq!(run(vec![1., 0.]), ["说话人 1", "甲"]);
        assert_eq!(run(vec![0.8, -0.6]), ["说话人 1", "说话人 2"]);
    }

    #[test]
    fn brief_return_requires_unambiguous_acoustic_evidence_without_overlap() {
        let spans = [
            (0, 2000, 0),
            (2000, 4000, 1),
            (4000, 4800, 2),
            (4000, 4500, 0),
        ];
        let run = |spans: &[Span], v| {
            label_groups(
                &[0, 1, 2],
                spans,
                &[vec![1., 0., 0.], vec![0., 1., 0.], v],
                &[(0, 2000), (2000, 4000), (4000, 4800)],
                &mut Clusters::default(),
                &[],
            )
        };
        assert_eq!(run(&spans[..3], vec![0.6, 0., 0.8])[2], "说话人 1");
        assert_eq!(run(&spans, vec![0.6, 0., 0.8])[2], "说话人 3");
        assert_eq!(run(&spans[..3], vec![0.6, 0.58, 0.55])[2], "说话人 3");
    }
}
