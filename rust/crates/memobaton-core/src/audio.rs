//! PCM audio helpers for Memo Core.
//! Format: 16kHz, 16-bit signed little-endian mono PCM.

use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

pub const SAMPLE_RATE: u32 = 16_000;
pub const SAMPLE_WIDTH: usize = 2;
pub const CHANNELS: u16 = 1;
pub const BYTES_PER_SECOND: usize = SAMPLE_RATE as usize * SAMPLE_WIDTH * CHANNELS as usize;
pub const MAX_RECORDING_BYTES: usize = BYTES_PER_SECOND * 60; // 1_920_000 bytes

pub fn duration_s(pcm: &[u8]) -> f64 {
    pcm.len() as f64 / BYTES_PER_SECOND as f64
}

/// Build a canonical RIFF/WAVE header + payload for 16kHz 16-bit mono PCM.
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
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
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

/// Only clean up a partial file if this operation created it. Existing audio
/// must survive a name collision or a subsequent failed write.
pub fn write_wav_synced(path: &Path, pcm: &[u8]) -> io::Result<()> {
    let mut file = File::options().write(true).create_new(true).open(path)?;
    let result = (|| {
        file.write_all(&encode_wav(pcm))?;
        file.sync_all()?;
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    drop(file);
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

/// Compute recording filename matching Python `ingest.audio_filename`.
pub fn audio_filename(started_at: DateTime<Utc>, source: &str) -> String {
    let stamp = started_at.format("%Y%m%dT%H%M%SZ").to_string();
    let mut safe = String::with_capacity(source.len().min(40));
    let mut prev_underscore = false;
    for ch in source.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            safe.push(ch);
            prev_underscore = false;
        } else if !prev_underscore {
            safe.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = safe.trim_matches('_');
    let safe_src = if trimmed.is_empty() {
        "src"
    } else if trimmed.len() > 40 {
        &trimmed[..40]
    } else {
        trimmed
    };
    let mut hasher = Sha256::new();
    hasher.update(stamp.as_bytes());
    hasher.update(safe_src.as_bytes());
    hasher.update(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_le_bytes(),
    );
    let suffix = hex::encode(&hasher.finalize()[..3]);
    format!("{stamp}_{safe_src}_{suffix}.wav")
}

/// Recording digest matching Python `hashlib.sha256(to_iso(device_at).encode() + pcm).hexdigest()`.
pub fn recording_digest(device_at_iso: &str, pcm: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(device_at_iso.as_bytes());
    hasher.update(pcm);
    hex::encode(hasher.finalize())
}

/// Decode a RIFF/WAVE file into raw 16kHz 16-bit signed LE mono PCM bytes.
pub fn decode_wav_pcm16_mono_16k(wav: &[u8]) -> Result<Vec<u8>, String> {
    if wav.len() < 12 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".to_string());
    }
    let mut pos = 12usize;
    let mut fmt_ok = false;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= wav.len() {
        let chunk_id = &wav[pos..pos + 4];
        let chunk_size = u32::from_le_bytes([
            wav[pos + 4],
            wav[pos + 5],
            wav[pos + 6],
            wav[pos + 7],
        ]) as usize;
        pos += 8;
        let end = pos.saturating_add(chunk_size);
        if end > wav.len() {
            // Allow slightly truncated trailing data chunk only if we already validated fmt
            if chunk_id == b"data" && fmt_ok {
                data_slice = Some(&wav[pos..]);
                break;
            }
            return Err("truncated WAVE chunk".to_string());
        }
        if chunk_id == b"fmt " {
            if chunk_size < 16 {
                return Err("invalid WAVE fmt chunk".to_string());
            }
            let audio_format = u16::from_le_bytes([wav[pos], wav[pos + 1]]);
            let channels = u16::from_le_bytes([wav[pos + 2], wav[pos + 3]]);
            let sample_rate = u32::from_le_bytes([
                wav[pos + 4],
                wav[pos + 5],
                wav[pos + 6],
                wav[pos + 7],
            ]);
            let bits_per_sample = u16::from_le_bytes([wav[pos + 14], wav[pos + 15]]);
            if audio_format != 1 {
                return Err(format!("unsupported WAVE format {audio_format}, expected PCM (1)"));
            }
            if channels != CHANNELS {
                return Err(format!("unsupported channels {channels}, expected {CHANNELS}"));
            }
            if sample_rate != SAMPLE_RATE {
                return Err(format!("unsupported sample rate {sample_rate}, expected {SAMPLE_RATE}"));
            }
            if bits_per_sample != 16 {
                return Err(format!("unsupported bits per sample {bits_per_sample}, expected 16"));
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
        return Err("missing WAVE fmt chunk".to_string());
    }
    let pcm = data_slice.ok_or_else(|| "missing WAVE data chunk".to_string())?;
    if pcm.is_empty() || pcm.len() % 2 != 0 {
        return Err("WAVE PCM data must be non-empty even-length 16-bit samples".to_string());
    }
    Ok(pcm.to_vec())
}

/// Convert 16-bit signed little-endian PCM bytes to normalized `f32` samples in `[-1.0, 1.0)`.
pub fn pcm16_le_to_f32(pcm: &[u8]) -> Vec<f32> {
    let mut samples = Vec::with_capacity(pcm.len() / 2);
    for chunk in pcm.chunks_exact(2) {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]);
        samples.push(s as f32 / 32_768.0);
    }
    samples
}

/// Check that a recording id matches `^[a-f0-9]{24}$`.
pub fn is_valid_recording_id(id: &str) -> bool {
    id.len() == 24
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_audio_is_never_truncated_on_collision() {
        let path = std::env::temp_dir().join(crate::store::generate_uuid_v4());
        write_wav_synced(&path, &[1, 2]).unwrap();
        assert_eq!(write_wav_synced(&path, &[3, 4]).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), encode_wav(&[1, 2]));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn wav_header_is_valid_16k_mono_pcm() {
        let pcm = vec![0u8; 3200]; // 100ms
        let wav = encode_wav(&pcm);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);
        assert_eq!(u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]), 16000);
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16);
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(
            u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]),
            pcm.len() as u32
        );
        assert_eq!(wav.len(), 44 + pcm.len());
    }

    #[test]
    fn decode_wav_roundtrip_and_f32_conversion() {
        let mut pcm = Vec::new();
        for s in [0i16, 16_384, -16_384, i16::MIN, i16::MAX] {
            pcm.extend_from_slice(&s.to_le_bytes());
        }
        let wav = encode_wav(&pcm);
        let decoded = decode_wav_pcm16_mono_16k(&wav).unwrap();
        assert_eq!(decoded, pcm);
        let floats = pcm16_le_to_f32(&decoded);
        assert_eq!(floats.len(), 5);
        assert!((floats[0] - 0.0).abs() < 1e-6);
        assert!((floats[1] - 0.5).abs() < 1e-6);
        assert!((floats[2] + 0.5).abs() < 1e-6);
        assert!((floats[3] + 1.0).abs() < 1e-6);
        assert!(decode_wav_pcm16_mono_16k(b"not a wav").is_err());
    }

    #[test]
    fn recording_id_validation() {
        assert!(is_valid_recording_id("0123456789abcdef01234567"));
        assert!(!is_valid_recording_id("0123456789ABCDEF01234567"));
        assert!(!is_valid_recording_id("short"));
        assert!(!is_valid_recording_id("0123456789abcdef0123456g"));
    }

    #[test]
    fn ima_adpcm_roundtrip_and_validation() {
        // 10s sine wave @ 16kHz (160,000 samples = 320,000 bytes PCM -> 80,008 bytes ADPCM).
        let n = 160_000usize;
        let mut pcm = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = ((i as f64 * 2.0 * std::f64::consts::PI * 440.0 / 16_000.0).sin() * 12_000.0)
                .round() as i16;
            pcm.extend_from_slice(&v.to_le_bytes());
        }
        let encoded = encode_ima_adpcm_s16le(&pcm).unwrap();
        assert_eq!(encoded.len(), 80_008);
        let decoded = decode_ima_adpcm_s16le(&encoded, 320_000).unwrap();
        assert_eq!(decoded.len(), 320_000);

        let mut sig_pow = 0.0f64;
        let mut err_pow = 0.0f64;
        for i in 0..n {
            let o = i16::from_le_bytes([pcm[i * 2], pcm[i * 2 + 1]]) as f64;
            let d = i16::from_le_bytes([decoded[i * 2], decoded[i * 2 + 1]]) as f64;
            sig_pow += o * o;
            err_pow += (o - d) * (o - d);
        }
        let snr_db = 10.0 * (sig_pow / err_pow.max(1e-9)).log10();
        assert!(snr_db > 32.0, "expected SNR > 32 dB, got {snr_db:.2} dB");

        // Edge cases: 1, 2, 3 samples
        for samples in [
            vec![0i16],
            vec![1234i16, -2345i16],
            vec![1234i16, -2345i16, 4567i16],
        ] {
            let mut raw = Vec::new();
            for s in &samples {
                raw.extend_from_slice(&s.to_le_bytes());
            }
            let enc = encode_ima_adpcm_s16le(&raw).unwrap();
            let dec = decode_ima_adpcm_s16le(&enc, 1024).unwrap();
            assert_eq!(dec.len(), raw.len());
            assert_eq!(&dec[0..2], &raw[0..2]); // exact first sample
        }

        // Validation failures
        assert!(decode_ima_adpcm_s16le(&[0u8; 4], 1024).is_err()); // too short
        assert!(decode_ima_adpcm_s16le(&encoded, 1000).is_err()); // exceeds max_pcm_bytes
        let mut bad_idx = encoded.clone();
        bad_idx[6] = 89;
        assert!(decode_ima_adpcm_s16le(&bad_idx, 320_000).is_err()); // invalid step index
        assert!(decode_ima_adpcm_s16le(&encoded[..encoded.len() - 1], 320_000).is_err()); // truncated
    }
}

const IMA_INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408,
    449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630,
    9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];

/// Encode 16-bit little-endian mono PCM into a compact IMA-ADPCM frame (~4x smaller).
///
/// Header (8 bytes):
/// - `[0..4]`: `sample_count` (u32 LE)
/// - `[4..6]`: `first_sample` (i16 LE, exact initial predictor)
/// - `[6]`: `initial_step_index` (u8, 0..=88)
/// - `[7]`: reserved (0)
///
/// Followed by `((sample_count - 1) + 1) / 2` bytes of 4-bit nibbles (low nibble first).
pub fn encode_ima_adpcm_s16le(pcm: &[u8]) -> Result<Vec<u8>, String> {
    if pcm.is_empty() || pcm.len() % 2 != 0 {
        return Err("invalid pcm byte length".into());
    }
    let sample_count = pcm.len() / 2;
    let count_u32 = u32::try_from(sample_count).map_err(|_| "pcm too large".to_string())?;
    let first = i16::from_le_bytes([pcm[0], pcm[1]]);
    let nibble_bytes = (sample_count - 1).div_ceil(2);
    let mut out = Vec::with_capacity(8 + nibble_bytes);
    out.extend_from_slice(&count_u32.to_le_bytes());
    out.extend_from_slice(&first.to_le_bytes());
    out.push(0u8); // initial step index
    out.push(0u8); // reserved

    let mut predictor = first as i32;
    let mut index = 0i32;
    let mut low_nibble: Option<u8> = None;

    for i in 1..sample_count {
        let sample = i16::from_le_bytes([pcm[i * 2], pcm[i * 2 + 1]]) as i32;
        let mut diff = sample - predictor;
        let sign = if diff < 0 {
            diff = -diff;
            8u8
        } else {
            0u8
        };
        let step = IMA_STEP_TABLE[index as usize];
        let mut nibble = 0u8;
        let mut delta = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            delta += step;
        }
        if diff >= (step >> 1) {
            nibble |= 2;
            diff -= step >> 1;
            delta += step >> 1;
        }
        if diff >= (step >> 2) {
            nibble |= 1;
            delta += step >> 2;
        }
        predictor = (predictor + if sign != 0 { -delta } else { delta }).clamp(-32768, 32767);
        let code = nibble | sign;
        index = (index + IMA_INDEX_TABLE[code as usize]).clamp(0, 88);

        if let Some(lo) = low_nibble.take() {
            out.push(lo | (code << 4));
        } else {
            low_nibble = Some(code);
        }
    }
    if let Some(lo) = low_nibble {
        out.push(lo);
    }
    Ok(out)
}

/// Decode an IMA-ADPCM frame produced by `encode_ima_adpcm_s16le` back to 16-bit LE mono PCM.
pub fn decode_ima_adpcm_s16le(encoded: &[u8], max_pcm_bytes: usize) -> Result<Vec<u8>, String> {
    if encoded.len() < 8 {
        return Err("adpcm payload too short".into());
    }
    let sample_count =
        u32::from_le_bytes([encoded[0], encoded[1], encoded[2], encoded[3]]) as usize;
    if sample_count == 0 {
        return Err("adpcm sample_count is zero".into());
    }
    let pcm_bytes = sample_count
        .checked_mul(2)
        .ok_or_else(|| "adpcm sample_count overflow".to_string())?;
    if pcm_bytes > max_pcm_bytes {
        return Err("adpcm decoded size exceeds limit".into());
    }
    let initial_index = encoded[6];
    if initial_index > 88 {
        return Err("adpcm initial step index out of range".into());
    }
    let expected_len = 8 + (sample_count - 1).div_ceil(2);
    if encoded.len() != expected_len {
        return Err("adpcm payload length mismatch".into());
    }

    let first = i16::from_le_bytes([encoded[4], encoded[5]]);
    let mut out = Vec::with_capacity(pcm_bytes);
    out.extend_from_slice(&first.to_le_bytes());

    let mut predictor = first as i32;
    let mut index = initial_index as i32;
    let mut produced = 1usize;

    for &byte in &encoded[8..] {
        for shift in [0u8, 4u8] {
            if produced >= sample_count {
                break;
            }
            let code = (byte >> shift) & 0x0F;
            let step = IMA_STEP_TABLE[index as usize];
            let mut delta = step >> 3;
            if (code & 4) != 0 {
                delta += step;
            }
            if (code & 2) != 0 {
                delta += step >> 1;
            }
            if (code & 1) != 0 {
                delta += step >> 2;
            }
            predictor =
                (predictor + if (code & 8) != 0 { -delta } else { delta }).clamp(-32768, 32767);
            index = (index + IMA_INDEX_TABLE[(code & 7) as usize]).clamp(0, 88);
            out.extend_from_slice(&(predictor as i16).to_le_bytes());
            produced += 1;
        }
    }
    Ok(out)
}
