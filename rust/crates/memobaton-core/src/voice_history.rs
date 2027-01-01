//! Explicit owner-requested batches. A cursor alone never authorizes background work.
use super::*;
use crate::ops::{matching_voiceprints, VoiceprintProvider};

pub(super) const SCHEMA: &str = r#"
BEGIN IMMEDIATE;
DROP TRIGGER IF EXISTS voice_sample_added;
DROP TRIGGER IF EXISTS voice_sample_replaced;
DROP TRIGGER IF EXISTS voice_sample_appended;
CREATE TABLE IF NOT EXISTS voice_history(
 id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, cursor INTEGER NOT NULL);
INSERT OR IGNORE INTO voice_history VALUES(1,0,0);
CREATE TRIGGER IF NOT EXISTS voice_sample_added AFTER INSERT ON voiceprint_samples BEGIN
 UPDATE voice_history SET revision=revision+1,cursor=0;
END;
CREATE TRIGGER IF NOT EXISTS voice_sample_replaced AFTER UPDATE OF pcm ON voiceprint_samples BEGIN
 UPDATE voice_history SET revision=revision+1,cursor=0;
END;
CREATE TRIGGER IF NOT EXISTS voice_sample_appended AFTER INSERT ON voiceprint_additions BEGIN
 UPDATE voice_history SET revision=revision+1,cursor=0;
END;
CREATE TRIGGER IF NOT EXISTS voice_sample_forgotten AFTER DELETE ON voiceprint_samples BEGIN
 UPDATE voice_history SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS voice_extra_forgotten AFTER DELETE ON voiceprint_additions BEGIN
 UPDATE voice_history SET revision=revision+1;
END;
UPDATE voice_history SET cursor=0 WHERE cursor<>0;
COMMIT;
"#;

struct Candidate {
    id: i64,
    audio: i64,
    label: String,
    start: String,
    end: String,
}

fn match_turn(
    store: &Store,
    vp: &dyn VoiceprintProvider,
    s: &Candidate,
    profiles: &[(String, Vec<f32>)],
) -> Option<String> {
    let pcm = store.read_segment_audio_pcm(s.id).ok()??;
    let part = pcm.as_slice();
    if part.len() < 48000 || part.len() > 30 * 32000 {
        return None;
    }
    let vector = vp.enroll_pcm(part).ok()?;
    let (label, _) = crate::speaker::identify(&vector, profiles, 0.70)?;
    // Conflicting voiced windows veto the match. A short weak window cannot
    // establish identity by itself.
    for win in part.windows(48000).step_by(16000) {
        let v = vp.enroll_pcm(win).ok()?;
        if crate::speaker::identify(&v, profiles, 0.65).is_some_and(|(name, _)| name != label) {
            return None;
        }
    }
    Some(label)
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Cursor {
    revision: i64,
    until: i64,
}

#[derive(serde::Serialize)]
pub struct Batch {
    pub matched: usize,
    pub next: Option<Cursor>,
}

// Keep model work off the database lock. Changes to samples invalidate a
// previously approved pass, including any inference currently in flight.
pub fn rematch(
    store: &Store,
    vp: &dyn VoiceprintProvider,
    cursor: Option<Cursor>,
) -> Result<Batch, StoreError> {
    let key = vp.model_key();
    if key.is_empty() {
        return Err(StoreError::Io("missing_dependency".into()));
    }
    let mut cursor = match cursor {
        Some(c) => c,
        None => store.with_conn(|db| Ok(db.query_row(
            "SELECT revision, COALESCE((SELECT max(id) FROM segments),0) FROM voice_history WHERE id=1",
            [], |r| Ok(Cursor { revision:r.get(0)?, until:r.get(1)? }))?))?,
    };
    let profiles = matching_voiceprints(store, vp, &key)?;
    if profiles.is_empty() {
        return Err(StoreError::Io("missing_dependency".into()));
    }
    let start = std::time::Instant::now();
    let mut updates = Vec::new();
    for _ in 0..8 {
        let result = store.with_conn(|db| {
            Ok(db.query_row(
                "SELECT s.id,a.id,s.speaker_label,s.started_at,s.ended_at
                 FROM segments s JOIN audio a ON a.id=s.audio_id AND s.source_id=a.source_id
                 WHERE s.id<=?1 AND s.speaker_confirmed=0 AND coalesce(s.speaker,'')<>'me'
                 AND s.speaker_label GLOB '说话人 [0-9]*' AND substr(s.speaker_label,5) NOT GLOB '*[^0-9]*'
                 AND NOT EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=s.id)
                 AND NOT EXISTS(SELECT 1 FROM pending_voiceprints p WHERE p.segment_id=s.id AND p.status='pending')
                 ORDER BY s.id DESC LIMIT 1",
                [cursor.until],
                |r| Ok(Candidate {
                    id: r.get(0)?, audio: r.get(1)?, label: r.get(2)?,
                    start: r.get(3)?, end: r.get(4)?,
                }),
            ).optional()?)
        })?;
        let Some(s) = result else {
            cursor.until = 0;
            break;
        };
        cursor.until = s.id - 1;
        if let Some(name) = match_turn(store, vp, &s, &profiles) {
            updates.push((s, name));
        }
        if start.elapsed().as_secs() >= 2 {
            break;
        }
    }
    if vp.model_key() != key {
        return Err(StoreError::Io("missing_dependency".into()));
    }
    let matched = store.with_conn_mut(|db| {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let revision: i64 = tx.query_row("SELECT revision FROM voice_history WHERE id=1", [], |r| r.get(0))?;
        if revision != cursor.revision {
            return Err(StoreError::Sqlite("conflict: voiceprints changed".into()));
        }
        let mut count = 0;
        for (s, name) in updates {
            count += tx.execute(
                "UPDATE segments SET speaker_label=? WHERE id=? AND audio_id=? AND speaker_label=?
                 AND started_at=? AND ended_at=? AND speaker_confirmed=0 AND coalesce(speaker,'')<>'me'
                 AND NOT EXISTS(SELECT 1 FROM segment_edits e WHERE e.segment_id=segments.id)
                 AND NOT EXISTS(SELECT 1 FROM pending_voiceprints p WHERE p.segment_id=segments.id AND p.status='pending')",
                params![name,s.id,s.audio,s.label,s.start,s.end],
            )?;
        }
        tx.commit()?;
        Ok(count)
    })?;
    Ok(Batch {
        matched,
        next: (cursor.until > 0).then_some(cursor),
    })
}
