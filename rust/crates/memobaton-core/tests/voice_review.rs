//! Multi-device voice review and correction safety, using isolated local PCM.
use chrono::Utc;
use memobaton_core::{
    ops::{self, VoiceprintProvider},
    store::{generate_uuid_v4, Store},
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn isolated() -> (Temp, Store) {
    let root = Temp(std::env::temp_dir().join(format!("mb-voice-{}", generate_uuid_v4())));
    let store = Store::open(&root.0, false).unwrap();
    (root, store)
}

#[derive(Default)]
struct TestProvider(AtomicUsize);

impl VoiceprintProvider for TestProvider {
    fn name(&self) -> &str {
        "test-model"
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
    fn enroll_pcm(&self, pcm: &[u8]) -> Result<Vec<f32>, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(pcm.len(), 48_000);
        Ok(if pcm[0] == 90 {
            vec![0.7071, 0.7071]
        } else if pcm[0] == 120 {
            vec![0., 1.]
        } else {
            vec![1., 0.]
        })
    }
    fn identify_pcm(
        &self,
        _: &[u8],
        _: &[(String, Vec<f32>)],
    ) -> Result<Option<(String, f32)>, String> {
        unreachable!()
    }
}

#[test]
fn two_sources_one_person_review_playback_recompute_and_forget() {
    let (root, store) = isolated();
    let model = TestProvider::default();
    let desktop = [0, 8, 0, 248].repeat(24_000);
    // RMS 0.00366, below the normal speech gate.
    let mobile = [120, 0, 136, 255].repeat(24_000);
    let main = ops::save_pending_voice_sample(&store, "desk", "macos", &desktop).unwrap();
    let extra = ops::save_pending_voice_sample(&store, "phone", "mobile", &mobile).unwrap();
    ops::resolve_pending_with_provider(&store, &main.id, "confirm", Some("A"), &model, None)
        .unwrap();
    let first = ops::list_voiceprint_profiles(&store)
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(model.0.load(Ordering::SeqCst), 4);
    assert_eq!(first.samples.len(), 1);
    for target in [None, Some("missing")] {
        assert!(ops::resolve_pending_with_provider(
            &store,
            &extra.id,
            "append",
            Some("A"),
            &model,
            target
        )
        .is_err());
    }
    assert_eq!(
        ops::pending_voice_sample_pcm(&store, &extra.id)
            .unwrap()
            .unwrap(),
        mobile
    );
    assert_eq!(
        ops::matching_voiceprints(&store, &model, model.name())
            .unwrap()
            .len(),
        1
    );
    ops::resolve_pending_with_provider(
        &store,
        &extra.id,
        "append",
        Some("A"),
        &model,
        Some(&first.id),
    )
    .unwrap();
    drop(store);
    let store = Store::open(&root.0, false).unwrap();
    let profiles = ops::list_voiceprint_profiles(&store).unwrap();
    assert_eq!(profiles.len(), 1);
    let samples = &profiles[0].samples;
    assert_eq!(samples.len(), 2);
    assert_eq!(samples[0].source.as_deref(), Some("desk"));
    assert_eq!(samples[1].source.as_deref(), Some("phone"));
    assert_eq!(samples[1].device_kind.as_deref(), Some("mobile"));
    assert!(!serde_json::to_string(samples).unwrap().contains("pcm"));
    assert_eq!(
        ops::voiceprint_profile_pcm(&store, &samples[0].id)
            .unwrap()
            .unwrap(),
        desktop
    );
    assert_eq!(
        ops::voiceprint_profile_pcm(&store, &samples[1].id)
            .unwrap()
            .unwrap(),
        mobile
    );
    let db = rusqlite::Connection::open(&store.db_path).unwrap();
    db.execute(
        "UPDATE voiceprint_additions SET provider='other',embedding_json='[0]'",
        [],
    )
    .unwrap();
    let vectors = ops::matching_voiceprints(&store, &model, model.name()).unwrap();
    assert_eq!(vectors.len(), 2);
    assert!(vectors.contains(&("A".into(), vec![1., 0.])));
    assert!(vectors.contains(&("A".into(), vec![0., 1.])));
    assert_eq!(model.0.load(Ordering::SeqCst), 12);
    assert!(ops::forget_voiceprint(&store, &samples[1].id).unwrap());
    assert!(!ops::forget_voiceprint(&store, &samples[1].id).unwrap());
    assert!(ops::voiceprint_profile_pcm(&store, &samples[1].id)
        .unwrap()
        .is_none());
    assert_eq!(ops::load_voiceprint_embeddings(&store).unwrap().len(), 1);
    let again = ops::save_pending_voice_sample(&store, "phone", "mobile", &mobile).unwrap();
    ops::resolve_pending_with_provider(
        &store,
        &again.id,
        "append",
        Some("A"),
        &model,
        Some(&first.id),
    )
    .unwrap();
    assert!(ops::forget_voiceprint(&store, &first.id).unwrap());
    assert!(ops::load_voiceprint_embeddings(&store).unwrap().is_empty());
    for table in [
        "voiceprint_additions",
        "voiceprint_samples",
        "segments",
        "audio",
        "memories",
    ] {
        let count: i64 = db
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
}

#[test]
fn stale_speaker_review_cannot_overwrite_manual_correction_or_change_raw_text() {
    let (_root, store) = isolated();
    let now = Utc::now();
    let id = store
        .insert_segment("mic", "mic", now, now, None, "keep transcript")
        .unwrap();
    let a = ops::create_pending_voiceprint(&store, Some(id), "A", None).unwrap();
    let b = ops::create_pending_voiceprint(&store, Some(id), "B", None).unwrap();
    ops::resolve_pending_voiceprint(&store, &a.id, "confirm", Some("Alice")).unwrap();
    let error = ops::resolve_pending_voiceprint(&store, &b.id, "confirm", Some("Bob")).unwrap_err();
    assert!(error.to_string().contains("conflict:"));
    let row = store.get_segment_by_id(id).unwrap().unwrap();
    assert_eq!(row.speaker_label.as_deref(), Some("Alice"));
    assert!(rusqlite::Connection::open(&store.db_path)
        .unwrap()
        .query_row(
            "SELECT speaker_confirmed FROM segments WHERE id=?1",
            [id],
            |r| r.get::<_, bool>(0)
        )
        .unwrap());
    assert_eq!(row.text, "keep transcript");
    assert_eq!(ops::list_pending_voiceprints(&store, false).unwrap(), [b]);
    assert!(ops::list_voiceprint_profiles(&store).unwrap().is_empty());
}

#[test]
fn explicit_history_is_local_conservative_and_repeatable() {
    use memobaton_core::{audio::encode_wav, store::voice_history::rematch};
    let (_root, store) = isolated();
    let db = rusqlite::Connection::open(&store.db_path).unwrap();
    let model = TestProvider::default();
    db.execute_batch("INSERT INTO sources VALUES(1,'mic','mic');")
        .unwrap();
    for (id, first) in [(1, 0), (2, 120), (3, 0), (4, 120), (5, 0), (6, 90), (7, 0)] {
        let path = format!("{id}.wav");
        let pcm = [first, 8, 0, 248].repeat(12000);
        fs::write(store.audio_dir.join(&path), encode_wav(&pcm)).unwrap();
        db.execute("INSERT INTO audio(id,source_id,path,started_at,duration_s) VALUES(?1,1,?2,'2026-01-01T00:00:00Z',1.5)",rusqlite::params![id,path]).unwrap();
        db.execute("INSERT INTO segments(id,source_id,audio_id,started_at,ended_at,text,speaker_label,speaker_confirmed) VALUES(?1,1,?1,'2026-01-01T00:00:00Z','2026-01-01T00:00:01.500Z','original','说话人 1',?1=3)",[id]).unwrap();
    }
    db.execute(
        "UPDATE segments SET ended_at='2026-01-01T00:00:01Z' WHERE id=4",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO segment_edits(segment_id,previous_text,new_text,edited_by,edited_at)
      VALUES(7,'original','corrected','owner','2026-01-02T00:00:00Z')",
        [],
    )
    .unwrap();
    ops::create_pending_voiceprint(&store, Some(5), "A", None).unwrap();
    for (first, name) in [(0, "我"), (120, "B")] {
        let sample = ops::save_pending_voice_sample(
            &store,
            "mic",
            "mobile",
            &[first, 8, 0, 248].repeat(24000),
        )
        .unwrap();
        ops::resolve_pending_with_provider(&store, &sample.id, "confirm", Some(name), &model, None)
            .unwrap();
    }
    assert_eq!(
        db.query_row("SELECT cursor FROM voice_history", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let labels = || {
        db.prepare("SELECT speaker_label FROM segments WHERE text='original' ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(labels(), vec!["说话人 1"; 7]);
    assert_eq!(rematch(&store, &model, None).unwrap().matched, 2);
    assert_eq!(
        labels(),
        [
            "我",
            "B",
            "说话人 1",
            "说话人 1",
            "说话人 1",
            "说话人 1",
            "说话人 1"
        ]
    );
    assert_eq!(rematch(&store, &model, None).unwrap().matched, 0);
    assert_eq!(
        fs::read(store.audio_dir.join("1.wav")).unwrap(),
        encode_wav(&[0, 8, 0, 248].repeat(12000))
    );
}
