//! The recorder already supplies complete PCM blocks. Reuse Locket's 30 ms
//! onset / hangover rules without a streaming buffer or a second audio queue.
use super::rms;
use std::ops::Range;

pub(super) fn ranges(pcm: &[u8]) -> Vec<Range<usize>> {
    const SIZE: usize = 30 * 32;
    let levels: Vec<_> = pcm.chunks(SIZE).map(rms).collect();
    if levels.is_empty() {
        return Vec::new();
    }
    let peak = levels.iter().copied().fold(0., f32::max);
    if peak < 0.0015 {
        return Vec::new();
    }
    let mut ranked = levels.clone();
    let tenth = ranked.len() / 10;
    let floor = *ranked.select_nth_unstable_by(tenth, f32::total_cmp).1;
    // Permit quiet far-field speech in the presence of a lower noise floor.
    let threshold = if peak >= 3. * floor {
        (3. * floor).clamp(0.001, 0.008)
    } else {
        0.008
    };
    let mut runs = vec![];
    let (mut onset, mut quiet, mut voiced, mut start, mut prev_end) = (0, 0, 0, None, 0);
    for (i, level) in levels.iter().enumerate() {
        let active = *level >= threshold;
        if start.is_none() {
            onset = if active { onset + 1 } else { 0 };
            if onset < 3 {
                continue;
            }
            start = Some(i.saturating_sub(2 + 7).max(prev_end));
            voiced = 3;
        } else if active {
            voiced += 1;
        }
        quiet = if active { 0 } else { quiet + 1 };
        let a = start.unwrap();
        // A hard 30 s split used to leave a final 1–9 voiced frames
        // below the onset threshold. Move the cut back into the same run.
        let budget = if (1001..1010).contains(&(levels.len() - a)) {
            980
        } else {
            1000
        };
        let limit = i + 1 - a >= budget;
        if quiet >= 27 || limit || i + 1 == levels.len() {
            if voiced >= 10 {
                runs.push(a * SIZE..((i + 1) * SIZE).min(pcm.len()));
            }
            prev_end = i + 1;
            start = (limit && quiet < 27).then_some(prev_end);
            quiet = 0;
            onset = 0;
            voiced = 0;
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    fn clip(level: i16, frames: usize) -> Vec<u8> {
        level.to_le_bytes().repeat(frames * 480)
    }
    #[test]
    fn hard_limit_preserves_continuous_tail_without_duplicate_samples() {
        for count in [1001, 1009, 1010, 2001] {
            let pcm = clip(900, count);
            let runs = ranges(&pcm);
            assert_eq!(runs.first().unwrap().start, 0);
            assert_eq!(runs.last().unwrap().end, pcm.len());
            assert!(runs.iter().all(|r| r.len() <= 30 * 32000));
            assert!(runs.windows(2).all(|r| r[0].end == r[1].start));
        }
    }

    #[test]
    fn separates_pauses_not_transport_boundaries() {
        let quiet = clip(20, 40);
        let voice = clip(600, 50);
        let pcm = [&quiet[..], &voice, &quiet, &voice, &quiet].concat();
        assert_eq!(
            ranges(&pcm),
            vec![33 * 960..117 * 960, 123 * 960..207 * 960]
        );
        assert_eq!(
            ranges(&[&voice[..], &clip(0, 15), &voice].concat()).len(),
            1
        );
        assert_eq!(ranges(&clip(900, 2200)).len(), 3);
        assert_eq!(ranges(&clip(900, 16)), vec![0..16 * 960]);
        for pcm in [clip(0, 100), clip(150, 100), clip(2400, 4)] {
            assert!(ranges(&pcm).is_empty())
        }
        assert_eq!(
            ranges(&[&clip(0, 30)[..], &clip(120, 40)].concat()).len(),
            1
        );
    }
}
