use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use memobaton_desktop_core::audio::{
    decode_wav_pcm16_mono_16k, encode_wav, f32_to_pcm16_le, generate_recording_id,
    normalize_i16_to_pcm16_mono_16k, normalize_to_pcm16_mono_16k, ClipClock,
    DeterministicTestSource, PcmChunker, BYTES_PER_SECOND, SAMPLE_RATE,
};
use memobaton_desktop_core::config::{credential_fingerprint, DesktopMode, DesktopConfig, TargetBinding, TargetMode};
use memobaton_desktop_core::controller::DesktopController;
use memobaton_desktop_core::pairing::{
    claim_pairing_link, pair_local_cli, parse_pairing_link, preview_pairing_link, PairingError,
};
use memobaton_desktop_core::platform::{
    DeviceEvent, InMemoryAutostart, InMemoryDeviceMonitor, InMemoryPermissions,
    InMemorySecretStore, InMemoryTray, MicPermission, PermissionsAdapter, PlatformError,
    SecretStore,
};
use memobaton_desktop_core::queue::{QueueConfig, QueueError, QueuePauseReason, RecordingQueue};
use memobaton_desktop_core::server::{
    default_server_log_path, locate_server_binary, LocalServerConfig, LocalServerManager,
};
use serde_json::json;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "memobaton-desktop-test-{label}-{}",
        generate_recording_id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn make_target(url: &str, instance_id: &str, secret: &str, secret_ref: &str) -> TargetBinding {
    TargetBinding {
        mode: TargetMode::Remote,
        server_url: url.to_string(),
        instance_id: instance_id.to_string(),
        credential_fingerprint: credential_fingerprint(secret),
        device_name: "test-desktop".to_string(),
        recording_secret_ref: secret_ref.to_string(),
        console_secret_ref: None,
        managed_local: false,
        hub_name: None,
    }
}

#[test]
fn pcm_conversion_resampling_wav_and_chunking() {
    // 48kHz stereo 100ms -> 16kHz mono 100ms (1600 samples = 3200 bytes)
    let src_rate = 48_000u32;
    let frames = 4_800usize;
    let mut stereo = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let s = (2.0 * std::f32::consts::PI * 440.0 * (i as f32 / src_rate as f32)).sin() * 0.5;
        stereo.push(s);
        stereo.push(s);
    }
    let pcm = normalize_to_pcm16_mono_16k(&stereo, src_rate, 2).unwrap();
    assert_eq!(pcm.len(), (SAMPLE_RATE as usize / 10) * 2);

    // Asymmetric clipping matches desktop/src/pcm.js
    let clipped = f32_to_pcm16_le(&[-1.5, -1.0, 0.0, 1.0, 1.5, f32::NAN]);
    let vals: Vec<i16> = clipped
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    assert_eq!(vals, vec![-32768, -32768, 0, 32767, 32767, 0]);

    // i16 fast path & WAV roundtrip
    let i16_in: Vec<i16> = vec![0, 1000, -1000, 16384, -16384];
    let raw = normalize_i16_to_pcm16_mono_16k(&i16_in, SAMPLE_RATE, 1).unwrap();
    let wav = encode_wav(&raw);
    let decoded = decode_wav_pcm16_mono_16k(&wav).unwrap();
    assert_eq!(decoded, raw);

    // Chunker splits exact chunks and flushes remainder cleanly
    let mut chunker = PcmChunker::new(BYTES_PER_SECOND).unwrap(); // 1s chunks
    let input = vec![0u8; BYTES_PER_SECOND * 2 + 1600]; // 2.05s
    let ready = chunker.push(&input, 1_700_000_000_000).unwrap();
    assert_eq!(ready.len(), 2);
    assert_eq!(ready[0].pcm.len(), BYTES_PER_SECOND);
    assert_eq!(ready[1].pcm.len(), BYTES_PER_SECOND);
    assert_eq!(ready[0].started_at_ms, 1_700_000_000_000);
    assert_eq!(ready[1].started_at_ms, 1_700_000_001_000);
    assert_ne!(ready[0].recording_id, ready[1].recording_id);
    let tail = chunker.flush().unwrap();
    assert_eq!(tail.pcm.len(), 1600);
    assert_eq!(tail.started_at_ms, 1_700_000_002_000);
    assert!(chunker.flush().is_none());
}

#[test]
fn clip_clock_follows_monotonic_and_resyncs_after_sleep() {
    let mut clock = ClipClock::new(2_000);
    // Initial anchor: wall=10_000, mono=1_000 -> offset=9_000
    assert_eq!(clock.sample(10_000, 1_000), 10_000);
    // Small NTP drift (500ms) stays anchored to monotonic clock!
    assert_eq!(clock.sample(11_500, 2_000), 11_000);
    // Large sleep/wake jump (10_000ms) re-anchors!
    assert_eq!(clock.sample(30_000, 3_000), 30_000);
}

#[test]
fn queue_recovers_partial_and_enforces_quota_without_corrupting_existing() {
    let dir = temp_dir("quota");
    let mut qcfg = QueueConfig::new(&dir);
    qcfg.max_bytes = 6400; // fits 2 x 3200B clips
    let queue = RecordingQueue::open(qcfg.clone()).unwrap();
    let target = make_target("http://127.0.0.1:19991", "inst-a", "tok-a", "ref-a");
    let now = now_ms();

    let id1 = generate_recording_id();
    let id2 = generate_recording_id();
    let id3 = generate_recording_id();
    queue.enqueue(&target, "s1", &id1, now - 2000, &vec![1u8; 3200], now).unwrap();
    queue.enqueue(&target, "s1", &id2, now - 1000, &vec![2u8; 3200], now).unwrap();
    // Third clip exceeds quota -> refused without corrupting first two!
    let err = queue
        .enqueue(&target, "s1", &id3, now, &vec![3u8; 3200], now)
        .unwrap_err();
    assert!(matches!(err, QueueError::QueueFull));
    assert_eq!(queue.list_pending().unwrap().len(), 2);

    // Simulate crash leaving .partial and .tmp files in partition dir
    let existing = queue.list_pending().unwrap();
    let rel_parent = PathBuf::from(&existing[0].file_rel_path)
        .parent()
        .unwrap()
        .to_path_buf();
    let part_dir = dir.join("clips").join(rel_parent);
    std::fs::write(part_dir.join("orphan.pcm.tmp"), b"incomplete").unwrap();
    std::fs::write(part_dir.join("recovered.pcm.partial"), b"valid").unwrap();

    drop(queue);
    let reopened = RecordingQueue::open(qcfg).unwrap();
    assert!(!part_dir.join("orphan.pcm.tmp").exists());
    assert!(part_dir.join("recovered.pcm").exists());
    assert_eq!(reopened.list_pending().unwrap().len(), 2);
    assert_eq!(reopened.backoff_delay_ms(0), 5_000);
    assert_eq!(reopened.backoff_delay_ms(1), 10_000);
    assert_eq!(reopened.backoff_delay_ms(2), 20_000);
    let _ = std::fs::remove_dir_all(dir);
}

#[derive(Clone)]
struct MockServerState {
    instance_id: Arc<Mutex<String>>,
    header_instance_id: Arc<Mutex<String>>,
    uploads: Arc<AtomicUsize>,
    next_status: Arc<Mutex<Option<(u16, &'static str)>>>,
    received_ids: Arc<Mutex<Vec<String>>>,
}

async fn mock_instance(State(st): State<MockServerState>) -> Response {
    Json(json!({ "instance_id": *st.instance_id.lock().unwrap() })).into_response()
}

async fn mock_recordings(
    State(st): State<MockServerState>,
    headers: HeaderMap,
    _body: Bytes,
) -> Response {
    st.uploads.fetch_add(1, Ordering::SeqCst);
    let expected = st.header_instance_id.lock().unwrap().clone();
    let got = headers
        .get("x-memobaton-instance-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if got != expected {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "code": "instance_mismatch", "error": "mismatch" })),
        )
            .into_response();
    }
    if let Some((code, err_slug)) = st.next_status.lock().unwrap().take() {
        let mut resp = (
            StatusCode::from_u16(code).unwrap(),
            Json(json!({ "code": err_slug, "error": err_slug })),
        )
            .into_response();
        resp.headers_mut()
            .insert("x-memobaton-error", HeaderValue::from_static(err_slug));
        return resp;
    }
    if let Some(id) = headers.get("recording-id").and_then(|v| v.to_str().ok()) {
        st.received_ids.lock().unwrap().push(id.to_string());
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn spawn_mock_server(state: MockServerState) -> String {
    let app = Router::new()
        .route("/api/instance", get(mock_instance))
        .route("/api/recordings", post(mock_recordings))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn queue_prevents_cross_target_misdelivery_and_pauses_on_instance_mismatch() {
    let dir = temp_dir("isolation");
    let queue = RecordingQueue::open(QueueConfig::new(&dir)).unwrap();
    let secrets = InMemorySecretStore::default();
    secrets.set("tok-a", "secret-a").unwrap();
    secrets.set("tok-b", "secret-b").unwrap();

    let st_a = MockServerState {
        instance_id: Arc::new(Mutex::new("inst-WRONG".into())),
        header_instance_id: Arc::new(Mutex::new("inst-WRONG".into())),
        uploads: Arc::new(AtomicUsize::new(0)),
        next_status: Arc::new(Mutex::new(None)),
        received_ids: Arc::new(Mutex::new(Vec::new())),
    };
    let url_a = spawn_mock_server(st_a.clone()).await;

    let st_b = MockServerState {
        instance_id: Arc::new(Mutex::new("inst-b".into())),
        header_instance_id: Arc::new(Mutex::new("inst-b".into())),
        uploads: Arc::new(AtomicUsize::new(0)),
        next_status: Arc::new(Mutex::new(None)),
        received_ids: Arc::new(Mutex::new(Vec::new())),
    };
    let url_b = spawn_mock_server(st_b.clone()).await;

    let target_a = make_target(&url_a, "inst-a", "secret-a", "tok-a");
    let target_b = make_target(&url_b, "inst-b", "secret-b", "tok-b");
    let now = now_ms();
    let id_a = generate_recording_id();
    queue
        .enqueue(&target_a, "sess-a", &id_a, now, &vec![7u8; 3200], now)
        .unwrap();

    secrets.set("tok-a", "changed-token").unwrap();
    let changed = queue.flush_for_target(&target_a, &secrets, now).await.unwrap();
    assert_eq!(changed.paused_reason, Some(QueuePauseReason::MissingCredential));
    assert_eq!(changed.remaining, 1);
    assert_eq!(st_a.uploads.load(Ordering::SeqCst), 0);
    secrets.set("tok-a", "secret-a").unwrap();

    // 1. Preflight GET /api/instance detects mismatch -> pauses, NEVER sends POST!
    let out = queue.flush_for_target(&target_a, &secrets, now).await.unwrap();
    assert_eq!(out.paused_reason, Some(QueuePauseReason::InstanceMismatch));
    assert_eq!(out.uploaded, 0);
    assert_eq!(out.remaining, 1);
    assert_eq!(st_a.uploads.load(Ordering::SeqCst), 0);

    // 2. Flushing target_b NEVER uploads target_a's backlogged clip!
    let out_b = queue.flush_for_target(&target_b, &secrets, now).await.unwrap();
    assert_eq!(out_b.uploaded, 0);
    assert_eq!(st_b.uploads.load(Ordering::SeqCst), 0);
    assert_eq!(queue.list_pending().unwrap().len(), 1);

    // 3. Even if /api/instance lies and POST returns 409 instance_mismatch -> pause, DO NOT archive to failed/!
    *st_a.instance_id.lock().unwrap() = "inst-a".into();
    let out_409 = queue.flush_for_target(&target_a, &secrets, now).await.unwrap();
    assert_eq!(out_409.paused_reason, Some(QueuePauseReason::InstanceMismatch));
    assert_eq!(queue.list_pending().unwrap().len(), 1);
    assert_eq!(queue.list_failed().unwrap().len(), 0);

    // A permanent refusal preserves this file and the next clip advances in the same flush.
    let accepted = generate_recording_id();
    queue
        .enqueue(&target_a, "sess-a", &accepted, now + 1, &[8; 3200], now)
        .unwrap();
    *st_a.header_instance_id.lock().unwrap() = "inst-a".into();
    *st_a.next_status.lock().unwrap() = Some((409, "recording_conflict"));
    let out_conflict = queue.flush_for_target(&target_a, &secrets, now).await.unwrap();
    assert_eq!((out_conflict.failed_archived, out_conflict.uploaded), (1, 1));
    assert_eq!(st_a.received_ids.lock().unwrap().pop(), Some(accepted));
    assert!(queue.status().unwrap().last_error.is_some());
    assert_eq!(queue.list_pending().unwrap().len(), 0);
    assert_eq!(queue.list_failed().unwrap().len(), 1);

    // 5. Enqueue a fresh clip and upload normally -> 204
    let id_ok = generate_recording_id();
    queue
        .enqueue(&target_a, "sess-a", &id_ok, now, &vec![9u8; 3200], now)
        .unwrap();
    // A temporary outage must survive restart, back off, and replay the same clip.
    *st_a.next_status.lock().unwrap() = Some((503, "unavailable"));
    let offline = queue.flush_for_target(&target_a, &secrets, now).await.unwrap();
    assert_eq!(offline.remaining, 1);
    drop(queue);
    let queue = RecordingQueue::open(QueueConfig::new(&dir)).unwrap();
    let pending = queue.list_pending().unwrap();
    assert_eq!(pending[0].recording_id, id_ok);
    assert!(pending[0].next_retry_at_ms > now);
    let newer = generate_recording_id();
    queue
        .enqueue(&target_a, "sess-a", &newer, now + 1, &[4; 3200], now + 1)
        .unwrap();
    let waiting = queue
        .flush_for_target(&target_a, &secrets, now + 1)
        .await
        .unwrap();
    assert_eq!((waiting.uploaded, waiting.remaining), (0, 2));
    let out_ok = queue.flush_for_target(&target_a, &secrets, pending[0].next_retry_at_ms).await.unwrap();
    assert_eq!(out_ok.uploaded, 2);
    assert_eq!(
        st_a.received_ids.lock().unwrap().as_slice(),
        &[id_ok, newer]
    );
    let swapped = queue
        .enqueue(
            &target_a,
            "sess-a",
            &generate_recording_id(),
            now,
            &[3; 320],
            now,
        )
        .unwrap();
    std::fs::write(dir.join("clips").join(swapped.file_rel_path), [8; 320]).unwrap();
    let damaged = queue
        .flush_for_target(&target_a, &secrets, now)
        .await
        .unwrap();
    assert_eq!((damaged.failed_archived, damaged.uploaded), (1, 0));
    assert_eq!(st_a.received_ids.lock().unwrap().len(), 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pairing_link_strips_fragment_previews_without_consuming_and_claims_once() {
    // Reject public http:// pairing links
    assert!(parse_pairing_link("http://example.com/pair#pair=abcdefghijklmnop1234").is_err());
    // Reject missing fragment
    assert!(parse_pairing_link("https://example.com/pair").is_err());

    let consumed = Arc::new(AtomicBool::new(false));
    let secret = "pair_secret_0123456789abcdef";
    let expected_secret = secret.to_string();

    let app = Router::new()
        .route(
            "/api/pair/preview",
            get({
                let consumed = consumed.clone();
                let expected = expected_secret.clone();
                move |headers: HeaderMap| {
                    let consumed = consumed.clone();
                    let expected = expected.clone();
                    async move {
                        let got = headers
                            .get("x-memobaton-pair-secret")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if got != expected || consumed.load(Ordering::SeqCst) {
                            return StatusCode::GONE.into_response();
                        }
                        Json(json!({
                            "instance_id": "inst-remote-1",
                            "purpose": "desktop_recording",
                            "name": "macbook",
                            "scopes": ["transcript:write"],
                        }))
                        .into_response()
                    }
                }
            }),
        )
        .route(
            "/api/pair/claim",
            post({
                let consumed = consumed.clone();
                let expected = expected_secret.clone();
                move |headers: HeaderMap| {
                    let consumed = consumed.clone();
                    let expected = expected.clone();
                    async move {
                        let got = headers
                            .get("x-memobaton-pair-secret")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if got != expected || consumed.swap(true, Ordering::SeqCst) {
                            return StatusCode::GONE.into_response();
                        }
                        Json(json!({
                            "instance_id": "inst-remote-1",
                            "purpose": "desktop_recording",
                            "name": "macbook",
                            "scopes": ["transcript:write"],
                            "token": "lk_super_secret_token_value_1234567890",
                        }))
                        .into_response()
                    }
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let link = format!("http://{addr}/pair#pair={secret}");
    let parts = parse_pairing_link(&link).unwrap();
    assert!(!parts.sanitized_url.contains(secret));
    assert!(!format!("{parts:?}").contains(secret));

    // Preview twice does NOT consume
    let p1 = preview_pairing_link(&link).await.unwrap();
    let p2 = preview_pairing_link(&link).await.unwrap();
    assert_eq!(p1.instance_id, "inst-remote-1");
    assert_eq!(p2.purpose, "desktop_recording");
    assert!(!consumed.load(Ordering::SeqCst));

    // Claim succeeds once and redacts token in Debug
    let claimed = claim_pairing_link(&link, Some("macbook")).await.unwrap();
    assert!(!format!("{claimed:?}").contains("lk_super_secret_token_value"));
    assert_eq!(claimed.recording_token.expose(), "lk_super_secret_token_value_1234567890");

    // Replay MUST fail
    assert!(claim_pairing_link(&link, None).await.is_err());
}

#[tokio::test]
async fn controller_modes_mic_release_web_close_and_target_switch() {
    let dir = temp_dir("controller");
    let cfg = DesktopConfig::new(dir.clone(), free_port());
    let queue = Arc::new(RecordingQueue::open(QueueConfig::new(dir.join("queue"))).unwrap());
    let secrets = Arc::new(InMemorySecretStore::default());
    let autostart = Arc::new(InMemoryAutostart::default());
    let tray = Arc::new(InMemoryTray::default());
    let devices = Arc::new(InMemoryDeviceMonitor::default());
    let perms = Arc::new(InMemoryPermissions::default());
    let now = now_ms();

    let source = DeterministicTestSource::sine_wave("Built-in Mic", 48_000, 2, 200, 440.0, now);
    let source_handle = source.clone();

    let ctrl = DesktopController::new(
        cfg,
        queue.clone(),
        secrets,
        autostart,
        tray.clone(),
        devices.clone(),
        perms,
        Box::new(source),
    );

    // 1. BrowseOnly initially
    assert_eq!(ctrl.snapshot().unwrap().mode.mode, DesktopMode::BrowseOnly);

    // 2. Pair target A and record in RemoteRecordingOnly mode (local server STOPPED!)
    let target_a = make_target("http://127.0.0.1:19991", "inst-A", "sec-A", "ref-A");
    ctrl.set_target(target_a).unwrap();
    let sess_a = ctrl.start_recording().unwrap();
    assert!(source_handle.stats().handle_held);
    assert_eq!(
        ctrl.snapshot().unwrap().mode.mode,
        DesktopMode::RemoteRecordingOnly
    );

    // 3. Closing browser window does NOT stop recording!
    ctrl.on_web_window_opened();
    ctrl.on_web_window_closed();
    assert!(ctrl.snapshot().unwrap().recording.active);
    assert!(source_handle.stats().handle_held);

    // 4. Device events flush cleanly
    devices.push_event(DeviceEvent::SystemSleeping);
    devices.push_event(DeviceEvent::SystemResumed);
    let evs = ctrl.handle_device_events(now + 1000).unwrap();
    assert_eq!(evs.len(), 2);

    // 5. Switch target while recording -> partial clip flushed to ORIGINAL target A!
    let target_b = make_target("http://127.0.0.1:19992", "inst-B", "sec-B", "ref-B");
    let sess_b = ctrl.switch_target(target_b, now + 2000).unwrap().unwrap();
    assert_ne!(sess_a, sess_b);

    let pending = queue.list_pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].instance_id, "inst-A");
    assert_eq!(pending[0].session_id, sess_a);
    assert_eq!(pending[0].target_url, "http://127.0.0.1:19991");

    // 6. Stop recording -> mic handle cleanly released!
    ctrl.stop_recording(now + 3000).unwrap();
    assert!(!source_handle.stats().handle_held);
    assert_eq!(source_handle.stats().close_count, 3); // SystemResumed restart, target switch, stop
    assert_eq!(ctrl.snapshot().unwrap().mode.mode, DesktopMode::BrowseOnly);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn end_to_end_real_memobaton_server_pair_local_upload_and_idempotent_replay() {
    // Locate compiled memobaton-server binary relative to workspace root (with legacy fallback).
    let workspace_server = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/debug/memobaton-server");
    let legacy_server = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/debug/memophin-server");
    let Some(server_bin) = locate_server_binary(Some(&workspace_server))
        .or_else(|| locate_server_binary(Some(&legacy_server)))
    else {
        eprintln!(
            "skipping real memobaton-server test: binary not found at {}",
            workspace_server.display()
        );
        return;
    };

    let dir = temp_dir("real-server");
    let data_dir = dir.join("server-data");
    let port = free_port();
    let cfg = DesktopConfig::new(dir.clone(), port);
    let queue = Arc::new(RecordingQueue::open(QueueConfig::new(dir.join("queue"))).unwrap());
    let secrets = Arc::new(InMemorySecretStore::default());
    let autostart = Arc::new(InMemoryAutostart::default());
    let tray = Arc::new(InMemoryTray::default());
    let devices = Arc::new(InMemoryDeviceMonitor::default());
    let perms = Arc::new(InMemoryPermissions::default());
    let now = now_ms();

    let source = DeterministicTestSource::sine_wave("Test Mic", 48_000, 1, 200, 440.0, now);
    let source_handle = source.clone();

    let ctrl = DesktopController::new(
        cfg,
        queue.clone(),
        secrets.clone(),
        autostart,
        tray,
        devices,
        perms,
        Box::new(source),
    );

    // 1. Pair local BEFORE starting server (uses pair-local --json)
    let paired1 = pair_local_cli(&server_bin, &data_dir, None, None).unwrap();
    assert!(paired1.ready);
    assert!(!format!("{paired1:?}").contains(paired1.console_token.expose()));
    assert!(!format!("{paired1:?}").contains(paired1.recording_token.expose()));

    // Second pair-local reuses existing valid tokens
    let paired2 = pair_local_cli(
        &server_bin,
        &data_dir,
        Some(paired1.console_token.expose()),
        Some(paired1.recording_token.expose()),
    )
    .unwrap();
    assert_eq!(paired1.instance_id, paired2.instance_id);
    assert_eq!(paired1.recording_token.expose(), paired2.recording_token.expose());

    // 2. Start real local memophin-server on isolated temp dir + unused port
    let srv = ctrl
        .start_local_server(LocalServerConfig {
            binary_path: server_bin,
            data_dir: data_dir.clone(),
            host: "127.0.0.1".into(),
            port,
            require_token: true,
            web_dir: None,
            desktop_control_url: None,
            desktop_control_token_file: None,
        })
        .await
        .unwrap();
    assert!(srv.running);
    assert_eq!(srv.instance_id.as_deref(), Some(paired1.instance_id.as_str()));
    assert_eq!(ctrl.snapshot().unwrap().mode.mode, DesktopMode::LocalServerOnly);

    // 3. Configure target & record -> LocalServerAndRecording mode
    secrets
        .set("local:recording", paired1.recording_token.expose())
        .unwrap();
    let target = TargetBinding {
        mode: TargetMode::Local,
        server_url: format!("http://127.0.0.1:{port}"),
        instance_id: paired1.instance_id.clone(),
        credential_fingerprint: credential_fingerprint(paired1.recording_token.expose()),
        device_name: "desktop-test".into(),
        recording_secret_ref: "local:recording".into(),
        console_secret_ref: None,
        managed_local: true,
        hub_name: None,
    };
    ctrl.set_target(target.clone()).unwrap();
    ctrl.start_recording().unwrap();
    assert_eq!(
        ctrl.snapshot().unwrap().mode.mode,
        DesktopMode::LocalServerAndRecording
    );

    // Stop recording -> flushes audio, releases mic, leaves local server RUNNING!
    let flushed = ctrl.stop_recording(now).unwrap();
    assert_eq!(flushed, 1);
    assert!(!source_handle.stats().handle_held);
    assert_eq!(ctrl.snapshot().unwrap().mode.mode, DesktopMode::LocalServerOnly);

    let pending_clip = queue.list_pending().unwrap().pop().unwrap();
    let clip_path = dir.join("queue").join("clips").join(&pending_clip.file_rel_path);
    let saved_pcm = std::fs::read(&clip_path).unwrap();

    // 4. Upload to real memophin-server -> 204 No Content
    let out1 = ctrl.flush_queue(now).await.unwrap();
    assert_eq!(out1.uploaded, 1);
    assert_eq!(out1.remaining, 0);

    // 5. Idempotent replay with EXACT same recording_id, recorded_at_ms, and PCM -> still 204!
    queue
        .enqueue(
            &target,
            &pending_clip.session_id,
            &pending_clip.recording_id,
            pending_clip.recorded_at_ms,
            &saved_pcm,
            now,
        )
        .unwrap();
    let out2 = ctrl.flush_due_queue(now).await.unwrap().unwrap();
    assert_eq!(out2.uploaded, 1);
    assert_eq!(out2.remaining, 0);

    // A delayed predecessor is accepted after its successor; replay must
    // preserve the original time without a second receipt or audio row.
    let late = generate_recording_id();
    for _ in 0..2 {
        queue
            .enqueue(
                &target,
                &pending_clip.session_id,
                &late,
                pending_clip.recorded_at_ms - 30_000,
                &saved_pcm,
                now,
            )
            .unwrap();
        let out = ctrl.flush_queue(now).await.unwrap();
        assert_eq!((out.uploaded, out.remaining), (1, 0));
    }
    ctrl.stop_local_server().unwrap();
    let db = rusqlite::Connection::open_with_flags(
        data_dir.join("memobaton.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let ids = db
        .prepare("SELECT r.recording_id FROM recording_receipts r JOIN audio a ON a.id=r.audio_id ORDER BY a.started_at")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(ids, [late, pending_clip.recording_id]);
    drop(db);
    assert!(!ctrl.snapshot().unwrap().local_server.running);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn end_to_end_live_memobaton_server_remote_pairing_preview_claim_and_upload() {
    let workspace_server = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/debug/memobaton-server");
    let legacy_server = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/debug/memophin-server");
    let Some(server_bin) = locate_server_binary(Some(&workspace_server))
        .or_else(|| locate_server_binary(Some(&legacy_server)))
    else {
        eprintln!(
            "skipping live remote pairing test: binary not found at {}",
            workspace_server.display()
        );
        return;
    };

    let dir = temp_dir("live-remote-pair");
    let data_dir = dir.join("server-data");
    let port = free_port();
    let server_url = format!("http://127.0.0.1:{port}");
    let mgr = LocalServerManager::new();

    // Bootstrap owner token + start isolated live memophin-server
    let paired_local = pair_local_cli(&server_bin, &data_dir, None, None).unwrap();
    let srv = mgr
        .start(LocalServerConfig {
            binary_path: server_bin,
            data_dir: data_dir.clone(),
            host: "127.0.0.1".into(),
            port,
            require_token: true,
            web_dir: None,
            desktop_control_url: None,
            desktop_control_token_file: None,
        })
        .await
        .unwrap();
    assert_eq!(
        srv.instance_id.as_deref(),
        Some(paired_local.instance_id.as_str())
    );

    // 1. Issue a one-time device_record pairing link via real POST /api/admin/pairing-links
    let client = reqwest::Client::new();
    let create_resp = client
        .post(format!("{server_url}/api/admin/pairing-links"))
        .bearer_auth(paired_local.console_token.expose())
        .header("x-memobaton-admin", "1")
        .header("x-memophin-admin", "1")
        .json(&json!({
            "purpose": "device_record",
            "name": "macbook-rec",
            "display_name": "MacBook Recorder",
            "ttl_secs": 300,
            "base_url": server_url,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::OK);
    let created: serde_json::Value = create_resp.json().await.unwrap();
    let pair_url = created["url"].as_str().unwrap().to_string();
    assert!(pair_url.contains("#pair="));

    // 2. Preview twice WITHOUT consuming (checks live display_name & instance_id)
    let p1 = preview_pairing_link(&pair_url).await.unwrap();
    let p2 = preview_pairing_link(&pair_url).await.unwrap();
    assert_eq!(p1.instance_id, paired_local.instance_id);
    assert_eq!(p1.purpose, "device_record");
    assert_eq!(p1.name, "MacBook Recorder");
    assert_eq!(p2.instance_id, paired_local.instance_id);
    assert_eq!(p1.scopes, vec!["transcript:write".to_string()]);

    // 3. Claim via live POST /api/pair/claim (secret MUST be in JSON body!)
    let claimed = claim_pairing_link(&pair_url, Some("macbook-rec"))
        .await
        .unwrap();
    assert_eq!(claimed.instance_id, paired_local.instance_id);
    assert_eq!(claimed.purpose, "device_record");
    assert_eq!(claimed.display_name, "MacBook Recorder");
    assert_eq!(claimed.device_name, "macbook-rec");
    assert_eq!(claimed.scopes, vec!["transcript:write".to_string()]);
    assert!(!claimed.recording_token.is_empty());
    assert!(!format!("{claimed:?}").contains(claimed.recording_token.expose()));

    for path in ["/api/admin/pairing-links", "/api/segments"] {
        let denied = client
            .get(format!("{server_url}{path}"))
            .bearer_auth(claimed.recording_token.expose())
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    }

    // 4. Second preview on live HTTP 200 { valid: false, reason: "claimed" } MUST return ExpiredOrUsed (NOT InvalidResponse!)
    let err_preview = preview_pairing_link(&pair_url).await.unwrap_err();
    assert!(
        matches!(err_preview, PairingError::ExpiredOrUsed),
        "expected PairingError::ExpiredOrUsed, got {err_preview:?}"
    );

    // 5. Second claim MUST fail with Conflict / ExpiredOrUsed
    let err_claim = claim_pairing_link(&pair_url, None).await.unwrap_err();
    assert!(
        matches!(err_claim, PairingError::Conflict(_) | PairingError::ExpiredOrUsed),
        "expected Conflict or ExpiredOrUsed on replay, got {err_claim:?}"
    );

    // 6. Upload a real recording chunk using the claimed token -> 204 No Content!
    let secrets = InMemorySecretStore::default();
    secrets
        .set("remote:rec", claimed.recording_token.expose())
        .unwrap();
    let target = TargetBinding {
        mode: TargetMode::Remote,
        server_url: server_url.clone(),
        instance_id: claimed.instance_id.clone(),
        credential_fingerprint: credential_fingerprint(claimed.recording_token.expose()),
        device_name: claimed.device_name.clone(),
        recording_secret_ref: "remote:rec".into(),
        console_secret_ref: None,
        managed_local: false,
        hub_name: None,
    };
    let queue = RecordingQueue::open(QueueConfig::new(dir.join("queue"))).unwrap();
    let now = now_ms();
    let rec_id = generate_recording_id();
    queue
        .enqueue(&target, "sess-pair", &rec_id, now, &vec![3u8; 3200], now)
        .unwrap();
    let outcome = queue.flush_for_target(&target, &secrets, now).await.unwrap();
    assert_eq!(outcome.uploaded, 1);
    assert_eq!(outcome.remaining, 0);
    assert!(outcome.paused_reason.is_none());

    mgr.stop().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn cpal_capture_helpers_and_stream_drop_release_on_stop() {
    use memobaton_desktop_core::audio::{AudioCaptureSource, CapturedFrame};
    use memobaton_desktop_core::capture::{
        f64_samples_to_f32, i16_samples_to_f32, i32_samples_to_f32, u16_samples_to_f32,
        CpalCaptureSource, FrameQueue,
    };

    // Sample format conversions (i16, u16, i32, f64 -> f32)
    let i16_f32 = i16_samples_to_f32(&[i16::MIN, 0, i16::MAX]);
    assert!((i16_f32[0] + 1.0).abs() < 1e-5);
    assert_eq!(i16_f32[1], 0.0);
    assert!((i16_f32[2] - 1.0).abs() < 1e-5);

    let u16_f32 = u16_samples_to_f32(&[0, 32_768, 65_535]);
    assert!((u16_f32[0] + 1.0).abs() < 1e-4);
    assert_eq!(u16_f32[1], 0.0);
    assert!((u16_f32[2] - 1.0).abs() < 1e-4);

    let i32_f32 = i32_samples_to_f32(&[i32::MIN, 0, i32::MAX]);
    assert!((i32_f32[0] + 1.0).abs() < 1e-5);
    assert_eq!(i32_f32[1], 0.0);
    assert!((i32_f32[2] - 1.0).abs() < 1e-5);

    let f64_f32 = f64_samples_to_f32(&[-1.5, 0.25, f64::NAN, 1.5]);
    assert_eq!(f64_f32, vec![-1.0, 0.25, 0.0, 1.0]);

    // Bounded FrameQueue drops oldest on overflow
    let fq = FrameQueue::new(2);
    for v in [1.0f32, 2.0, 3.0] {
        fq.push(CapturedFrame {
            samples: vec![v],
            sample_rate: 16_000,
            channels: 1,
            captured_at_ms: 1_700_000_000_000,
        });
    }
    assert_eq!(fq.len(), 2);
    assert_eq!(fq.dropped_frames(), 1);
    assert_eq!(fq.pop().unwrap().samples, vec![2.0]);
    assert_eq!(fq.pop().unwrap().samples, vec![3.0]);
    assert!(fq.pop().is_none());

    // Stream Drop Guard proves stop() synchronously drops the stream before returning
    struct MockStream {
        dropped: Arc<AtomicBool>,
    }
    impl Drop for MockStream {
        fn drop(&mut self) {
            self.dropped.store(true, Ordering::SeqCst);
        }
    }

    let dropped_flag = Arc::new(AtomicBool::new(false));
    let flag_for_factory = dropped_flag.clone();
    let mut cap = CpalCaptureSource::with_factory(
        None,
        "mock-mic".into(),
        8,
        move |_pref, q, _err| {
            flag_for_factory.store(false, Ordering::SeqCst);
            q.push(CapturedFrame {
                samples: vec![0.1, -0.1, 0.2, -0.2],
                sample_rate: 48_000,
                channels: 2,
                captured_at_ms: 1_700_000_000_000,
            });
            Ok((
                "Mock CoreAudio Mic".into(),
                MockStream {
                    dropped: flag_for_factory.clone(),
                },
            ))
        },
    );

    assert!(!cap.is_active());
    cap.start().unwrap();
    assert!(cap.is_active());
    assert_eq!(cap.device_name(), "Mock CoreAudio Mic");
    assert!(!dropped_flag.load(Ordering::SeqCst));
    assert!(cap.stats().stream_held);
    let f = cap.next_frame().unwrap().unwrap();
    assert_eq!(f.sample_rate, 48_000);
    assert_eq!(f.channels, 2);

    // Calling stop() MUST synchronously drop the stream handle before returning!
    cap.stop().unwrap();
    assert!(!cap.is_active());
    assert!(dropped_flag.load(Ordering::SeqCst));
    assert!(!cap.stats().stream_held);
    assert_eq!(cap.stats().open_count, 1);
    assert_eq!(cap.stats().close_count, 1);

    // Full pipeline check: u16 -> f32 -> normalize_to_pcm16_mono_16k -> PcmChunker -> RecordingQueue
    let u16_raw: Vec<u16> = (0..9_600)
        .map(|i| {
            let s = (2.0 * std::f32::consts::PI * 440.0 * (i as f32 / 48_000.0)).sin() * 0.5;
            ((s * 32_767.0) + 32_768.0) as u16
        })
        .collect();
    let f32_buf = u16_samples_to_f32(&u16_raw);
    let pcm = normalize_to_pcm16_mono_16k(&f32_buf, 48_000, 1).unwrap();
    let mut chunker = PcmChunker::new(BYTES_PER_SECOND).unwrap();
    let now = now_ms();
    assert!(chunker.push(&pcm, now).unwrap().is_empty());
    let chunk = chunker.flush().unwrap();
    let dir = temp_dir("cpal-pipeline");
    let queue = RecordingQueue::open(QueueConfig::new(&dir)).unwrap();
    let target = make_target("http://127.0.0.1:19991", "inst-cpal", "sec-cpal", "ref-cpal");
    queue
        .enqueue(&target, "sess-cpal", &chunk.recording_id, now, &chunk.pcm, now)
        .unwrap();
    assert_eq!(queue.list_pending().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn controller_requests_permission_when_not_determined_and_restarts_mic_on_device_and_power_events() {
    struct RequestingPermissions {
        status: Mutex<MicPermission>,
        request_calls: AtomicUsize,
    }
    impl PermissionsAdapter for RequestingPermissions {
        fn microphone_status(&self) -> Result<MicPermission, PlatformError> {
            Ok(*self.status.lock().unwrap())
        }
        fn request_microphone(&self) -> Result<MicPermission, PlatformError> {
            self.request_calls.fetch_add(1, Ordering::SeqCst);
            *self.status.lock().unwrap() = MicPermission::Granted;
            Ok(MicPermission::Granted)
        }
    }

    let dir = temp_dir("ctrl-perm-recover");
    let cfg = DesktopConfig::new(dir.clone(), free_port());
    let queue = Arc::new(RecordingQueue::open(QueueConfig::new(dir.join("queue"))).unwrap());
    let perms = Arc::new(RequestingPermissions {
        status: Mutex::new(MicPermission::NotDetermined),
        request_calls: AtomicUsize::new(0),
    });
    let devices = Arc::new(InMemoryDeviceMonitor::default());
    let source = DeterministicTestSource::new("Initial Mic", vec![]);
    let source_handle = source.clone();

    let ctrl = DesktopController::new(
        cfg,
        queue,
        Arc::new(InMemorySecretStore::default()),
        Arc::new(InMemoryAutostart::default()),
        Arc::new(InMemoryTray::default()),
        devices.clone(),
        perms.clone(),
        Box::new(source),
    );
    ctrl.set_target(make_target("http://127.0.0.1:19991", "inst-r", "sec", "ref"))
        .unwrap();

    // NotDetermined -> calls request_microphone() -> Granted -> starts capture!
    let _sess = ctrl.start_recording().unwrap();
    assert_eq!(perms.request_calls.load(Ordering::SeqCst), 1);
    assert_eq!(source_handle.stats().open_count, 1);
    assert_eq!(source_handle.stats().close_count, 0);

    devices.push_event(DeviceEvent::MicChanged {
        device_name: Some("Initial Mic".into()),
    });
    ctrl.handle_device_events(now_ms()).unwrap();
    assert_eq!(source_handle.stats().open_count, 1);

    // MicChanged restarts stream cleanly
    devices.push_event(DeviceEvent::MicChanged {
        device_name: Some("USB Headset".into()),
    });
    ctrl.handle_device_events(now_ms()).unwrap();
    assert_eq!(source_handle.stats().open_count, 2);
    assert_eq!(source_handle.stats().close_count, 1);
    assert!(source_handle.stats().handle_held);

    // SystemResumed restarts stream cleanly
    devices.push_event(DeviceEvent::SystemResumed);
    ctrl.handle_device_events(now_ms() + 1000).unwrap();
    assert_eq!(source_handle.stats().open_count, 3);
    assert_eq!(source_handle.stats().close_count, 2);
    assert!(source_handle.stats().handle_held);

    // MicDisconnected restarts stream cleanly
    devices.push_event(DeviceEvent::MicDisconnected {
        device_name: "USB Headset".into(),
    });
    ctrl.handle_device_events(now_ms() + 2000).unwrap();
    assert_eq!(source_handle.stats().open_count, 4);
    assert_eq!(source_handle.stats().close_count, 3);
    assert!(source_handle.stats().handle_held);

    let _ = ctrl.stop_recording(now_ms() + 3000);
    let _ = std::fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[tokio::test]
async fn local_server_manager_redirects_stderr_to_log_file_without_pipe_deadlock() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("log-redirect");
    let data_dir = dir.join("server-data");
    let script_path = dir.join("noisy-server.sh");
    let port = free_port();

    // Emit >128 KiB to stderr (exceeds default 64 KiB OS pipe buffer) then serve /api/instance.
    let script = format!(
        r#"#!/usr/bin/env bash
python3 -c 'import sys; sys.stderr.write(("x"*1024 + "\n")*140); sys.stderr.flush()'
python3 -c '
import http.server, json
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({{"instance_id": "inst-log-test"}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args): pass
http.server.HTTPServer(("127.0.0.1", {port}), H).serve_forever()
'
"#
    );
    std::fs::write(&script_path, script).unwrap();
    let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script_path, perms).unwrap();

    let mgr = LocalServerManager::new();
    let status = mgr
        .start(LocalServerConfig {
            binary_path: script_path,
            data_dir: data_dir.clone(),
            host: "127.0.0.1".into(),
            port,
            require_token: false,
            web_dir: None,
            desktop_control_url: None,
            desktop_control_token_file: None,
        })
        .await
        .unwrap();
    assert!(status.running);
    assert_eq!(status.instance_id.as_deref(), Some("inst-log-test"));

    let log_path = default_server_log_path(&data_dir);
    assert!(log_path.is_file());
    let log_len = std::fs::metadata(&log_path).unwrap().len();
    assert!(
        log_len > 100 * 1024,
        "expected >100 KiB stderr redirected to log file, got {log_len}"
    );

    mgr.stop().unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn interrupted_stream_rebuild_requires_healthy_audio_before_another_retry() {
    use memobaton_desktop_core::{audio::AudioError, capture::CpalCaptureSource};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let opens = Arc::new(AtomicUsize::new(0));
    let count = opens.clone();
    let mic =
        CpalCaptureSource::with_factory(None, "default".into(), 4, move |_, frames, error| {
            if count.fetch_add(1, Ordering::Relaxed) == 1 {
                for i in 0..4 {
                    frames.push(memobaton_desktop_core::audio::CapturedFrame {
                        samples: vec![0.01; 15 * 16000],
                        sample_rate: 16000,
                        channels: 1,
                        captured_at_ms: now_ms() - 60000 + i * 15000,
                    });
                }
            }
            *error.lock().unwrap() = Some(AudioError::StreamInterrupted("lost".into()));
            Ok(("test".into(), ()))
        });
    let dir = temp_dir("ctrl-reopen");
    let ctrl = DesktopController::new(
        DesktopConfig::new(dir.clone(), free_port()),
        Arc::new(RecordingQueue::open(QueueConfig::new(dir.join("queue"))).unwrap()),
        Arc::new(InMemorySecretStore::default()),
        Arc::new(InMemoryAutostart::default()),
        Arc::new(InMemoryTray::default()),
        Arc::new(InMemoryDeviceMonitor::default()),
        Arc::new(InMemoryPermissions::default()),
        Box::new(mic),
    );
    ctrl.set_target(make_target("http://127.0.0.1:19991", "inst-r", "sec", "ref")).unwrap();
    ctrl.start_recording().unwrap();
    ctrl.pump_capture(now_ms()).unwrap();
    ctrl.pump_capture(now_ms()).unwrap();
    assert!(ctrl.pump_capture(now_ms()).unwrap_err().to_string().contains("lost"));
    ctrl.pause_recording(now_ms()).unwrap();
    assert!(!ctrl.is_recording_active());
    assert_eq!(opens.load(Ordering::Relaxed), 3);
    drop(ctrl);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn interrupted_publication_recovers_only_complete_bound_audio_once() {
    let dir = temp_dir("journal");
    let cfg = QueueConfig::new(&dir);
    let queue = RecordingQueue::open(cfg.clone()).unwrap();
    let target = make_target("http://127.0.0.1:19991", "inst-a", "tok-a", "ref-a");
    let now = now_ms();
    let mut items = vec![];
    for n in 0..5 {
        let id = generate_recording_id();
        let item = queue
            .enqueue(&target, "session", &id, now - 3 + n, &[1; 320], now)
            .unwrap();
        assert!(queue
            .enqueue(&target, "session", &id, now - 3 + n, &[2; 320], now)
            .is_err());
        items.push(item);
    }
    drop(queue);
    let db = rusqlite::Connection::open(dir.join("queue.sqlite3")).unwrap();
    db.execute("UPDATE queue_items SET state='writing'", [])
        .unwrap();
    drop(db);
    let path = |n: usize| dir.join("clips").join(&items[n].file_rel_path);
    std::fs::rename(path(0), path(0).with_extension("pcm.partial")).unwrap();
    std::fs::rename(path(2), path(2).with_extension("pcm.tmp")).unwrap();
    std::fs::write(path(3), [3; 12]).unwrap();
    std::fs::write(path(4), [2; 320]).unwrap();
    for _ in 0..2 {
        let reopened = RecordingQueue::open(cfg.clone()).unwrap();
        assert_eq!(reopened.list_pending().unwrap(), items[..3]);
        let failed = reopened.list_failed().unwrap();
        assert_eq!(failed.len(), 2);
        assert_eq!(failed[0].recording_id, items[3].recording_id);
        assert_eq!(failed[1].recording_id, items[4].recording_id);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn transport_boundary_keeps_phrase_and_all_samples_on_one_clock() {
    let mut pcm = vec![7; 10 * BYTES_PER_SECOND];
    pcm[9000 * 32..9200 * 32].fill(0);
    let mut chunker = PcmChunker::from_duration_secs(10).unwrap();
    let first = chunker.push(&pcm, 1000).unwrap().pop().unwrap();
    let tail = chunker.flush().unwrap();
    assert_eq!(first.pcm.len(), 9100 * 32);
    assert_eq!(tail.started_at_ms, 10100);
    assert_ne!(first.recording_id, tail.recording_id);
    assert_eq!([first.pcm, tail.pcm].concat(), pcm);
}

#[test]
fn hour_of_synthetic_pcm_survives_repeated_pause_cuts_without_gaps() {
    let mut chunker = PcmChunker::from_duration_secs(30).unwrap();
    let mut second = vec![5; BYTES_PER_SECOND];
    second[16000..24000].fill(0);
    let mut total = 0;
    let mut check = |clip: memobaton_desktop_core::audio::PcmChunk| {
        assert_eq!(clip.started_at_ms, 1_700_000_000_000 + (total / 32) as i64);
        assert!(clip.pcm.len() <= 30 * BYTES_PER_SECOND);
        total += clip.pcm.len();
    };
    for i in 0..3600 {
        for clip in chunker.push(&second, 1_700_000_000_000 + i * 1000).unwrap() {
            check(clip);
        }
    }
    if let Some(tail) = chunker.flush() {
        check(tail);
    }
    assert_eq!(total, 3600 * BYTES_PER_SECOND);
}

#[tokio::test]
async fn repeated_503_keeps_fifo_until_recovery() {
    let dir = temp_dir("retry-fifo");
    let secrets = InMemorySecretStore::default();
    secrets.set("tok-a", "secret-a").unwrap();
    let st = MockServerState {
        instance_id: Arc::new(Mutex::new("inst-a".into())),
        header_instance_id: Arc::new(Mutex::new("inst-a".into())),
        uploads: Arc::new(AtomicUsize::new(0)),
        next_status: Arc::new(Mutex::new(None)),
        received_ids: Arc::new(Mutex::new(Vec::new())),
    };
    let url = spawn_mock_server(st.clone()).await;
    let target = make_target(&url, "inst-a", "secret-a", "tok-a");
    let now = now_ms();
    let mut queue = RecordingQueue::open(QueueConfig::new(&dir)).unwrap();
    let (head, tail) = (generate_recording_id(), generate_recording_id());
    queue
        .enqueue(&target, "s", &head, now - 2000, &[1; 3200], now)
        .unwrap();
    queue
        .enqueue(&target, "s", &tail, now - 1000, &[2; 3200], now)
        .unwrap();
    let mut clock = now;
    for i in 1..=100 {
        *st.next_status.lock().unwrap() = Some((503, "unavailable"));
        let out = queue
            .flush_for_target(&target, &secrets, clock)
            .await
            .unwrap();
        let pending = queue.list_pending().unwrap();
        assert_eq!(
            pending[0].next_retry_at_ms - clock,
            queue.backoff_delay_ms(i - 1) as i64
        );
        assert_eq!(pending[0].recording_id, head);
        assert_eq!(pending[0].attempts, i);
        assert_eq!(out.failed_archived, 0);
        assert_eq!((out.uploaded, out.remaining), (0, 2));
        assert_eq!(pending[1].attempts, 0);
        if i == 2 || i == 50 {
            drop(queue);
            queue = RecordingQueue::open(QueueConfig::new(&dir)).unwrap();
        }
        let before = st.uploads.load(Ordering::SeqCst);
        queue
            .flush_for_target(&target, &secrets, pending[0].next_retry_at_ms - 1)
            .await
            .unwrap();
        assert_eq!(st.uploads.load(Ordering::SeqCst), before);
        clock = pending[0].next_retry_at_ms;
    }
    drop(queue);
    let queue = RecordingQueue::open(QueueConfig::new(&dir)).unwrap();
    assert!(queue.list_failed().unwrap().is_empty());
    assert!(st.received_ids.lock().unwrap().is_empty());
    assert_eq!(st.uploads.load(Ordering::SeqCst), 100);
    let original = &queue.list_pending().unwrap()[0];
    assert_eq!(original.recorded_at_ms, now - 2000);
    assert_eq!(
        std::fs::read(dir.join("clips").join(&original.file_rel_path)).unwrap(),
        [1; 3200]
    );
    // A new recording cannot bypass the delayed head or change its binding.
    let fresh = generate_recording_id();
    queue
        .enqueue(&target, "s", &fresh, now, &[3; 3200], now)
        .unwrap();
    secrets.set("tok-b", "secret-b").unwrap();
    let other = make_target(&url, "inst-a", "secret-b", "tok-b");
    assert_eq!(
        queue
            .flush_for_target(&other, &secrets, clock)
            .await
            .unwrap()
            .uploaded,
        0
    );
    let progress = queue
        .flush_for_target(&target, &secrets, clock - 1)
        .await
        .unwrap();
    assert_eq!((progress.uploaded, progress.remaining), (0, 3));
    let out = queue
        .flush_for_target(&target, &secrets, clock)
        .await
        .unwrap();
    assert_eq!(
        (out.uploaded, out.remaining, out.failed_archived),
        (3, 0, 0)
    );
    assert_eq!(
        st.received_ids.lock().unwrap().as_slice(),
        &[head, tail, fresh]
    );
    queue
        .flush_for_target(&target, &secrets, clock)
        .await
        .unwrap();
    assert_eq!(st.uploads.load(Ordering::SeqCst), 103);
    drop(queue);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn preflight_and_post_outage_back_off_the_binding() {
    let dir = temp_dir("offline-backoff");
    let secrets = InMemorySecretStore::default();
    secrets.set("ref", "key").unwrap();
    let gets = Arc::new(AtomicUsize::new(0));
    let posts = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/api/instance",
            get({
                let gets = gets.clone();
                move || {
                    let n = gets.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if n < 4 {
                            StatusCode::SERVICE_UNAVAILABLE.into_response()
                        } else {
                            Json(json!({"instance_id":"inst-a"})).into_response()
                        }
                    }
                }
            }),
        )
        .route(
            "/api/recordings",
            post({
                let posts = posts.clone();
                move || {
                    let n = posts.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if n < 100 {
                            StatusCode::SERVICE_UNAVAILABLE
                        } else {
                            StatusCode::NO_CONTENT
                        }
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = make_target(
        &format!("http://{}", listener.local_addr().unwrap()),
        "inst-a",
        "key",
        "ref",
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut clock = now_ms();
    let queue = RecordingQueue::open(QueueConfig::new(&dir)).unwrap();
    for i in 0..20 {
        queue
            .enqueue(
                &target,
                "s",
                &generate_recording_id(),
                clock - 20 + i,
                &[1; 320],
                clock,
            )
            .unwrap();
    }
    for round in 1usize..=4 {
        let out = queue
            .flush_for_target(&target, &secrets, clock)
            .await
            .unwrap();
        assert_eq!(out.remaining, 20);
        clock = queue.list_pending().unwrap()[0].next_retry_at_ms;
        queue
            .flush_for_target(&target, &secrets, clock - 1)
            .await
            .unwrap();
        assert_eq!(gets.load(Ordering::SeqCst), round);
        assert_eq!(posts.load(Ordering::SeqCst), 0);
    }
    drop(queue);
    let queue = RecordingQueue::open(QueueConfig::new(&dir)).unwrap();
    queue
        .flush_for_target(&target, &secrets, clock - 1)
        .await
        .unwrap();
    assert_eq!(gets.load(Ordering::SeqCst), 4);
    for round in 1..=100 {
        let out = queue
            .flush_for_target(&target, &secrets, clock)
            .await
            .unwrap();
        assert_eq!((out.failed_archived, out.remaining), (0, 20));
        assert_eq!(posts.load(Ordering::SeqCst), round);
        let pending = queue.list_pending().unwrap();
        assert!(pending[1..].iter().all(|item| item.attempts == 0));
        clock = pending[0].next_retry_at_ms;
    }
    let out = queue
        .flush_for_target(&target, &secrets, clock)
        .await
        .unwrap();
    assert_eq!((out.uploaded, out.remaining), (20, 0));
    drop(queue);
    std::fs::remove_dir_all(dir).unwrap();
}

fn replay_host(
    dir: &std::path::Path,
    target: &TargetBinding,
    secrets: &Arc<InMemorySecretStore>,
    tray: &Arc<InMemoryTray>,
    enabled: bool,
    limit: u64,
) -> (DesktopController, Arc<RecordingQueue>) {
    let mut cfg = DesktopConfig::new(dir.to_path_buf(), free_port());
    cfg.recording.auto_upload = enabled;
    cfg.recording.chunk_seconds = 1;
    cfg.active_target = Some(target.clone());
    let mut qcfg = QueueConfig::new(dir);
    qcfg.max_bytes = limit;
    let queue = Arc::new(RecordingQueue::open(qcfg).unwrap());
    let ctrl = DesktopController::new(
        cfg,
        queue.clone(),
        secrets.clone(),
        Arc::new(InMemoryAutostart::default()),
        tray.clone(),
        Arc::new(InMemoryDeviceMonitor::default()),
        Arc::new(InMemoryPermissions::default()),
        Box::new(DeterministicTestSource::sine_wave(
            "mic",
            48_000,
            2,
            1000,
            440.0,
            now_ms(),
        )),
    );
    (ctrl, queue)
}

#[tokio::test]
async fn saved_remote_replays_while_local_is_active_without_retargeting() {
    let dir = temp_dir("saved-remote");
    let t = now_ms();
    let state = MockServerState {
        instance_id: Arc::new(Mutex::new("original".into())),
        header_instance_id: Arc::new(Mutex::new("original".into())),
        uploads: Arc::new(AtomicUsize::new(0)),
        next_status: Arc::new(Mutex::new(Some((503, "recording_paused")))),
        received_ids: Arc::new(Mutex::new(Vec::new())),
    };
    let url = spawn_mock_server(state.clone()).await;
    let remote = make_target(&url, "original", "key", "ref");
    let mut local = make_target(&url, "local", "different", "other");
    local.mode = TargetMode::Local;
    local.managed_local = true;
    let secrets = Arc::new(InMemorySecretStore::default());
    secrets.set("ref", "key").unwrap();
    let tray = Arc::new(InMemoryTray::default());
    let (ctrl, queue) = replay_host(&dir, &remote, &secrets, &tray, true, 64_000);
    let id = generate_recording_id();
    queue.enqueue(&remote, "s", &id, t, &[1; 320], t).unwrap();
    ctrl.switch_target(local.clone(), t).unwrap();
    assert!(ctrl.flush_due_queue(t).await.unwrap().is_none());
    ctrl.sync_saved_remote(Some(remote.clone()));
    assert_eq!(ctrl.flush_due_queue(t).await.unwrap().unwrap().remaining, 1);
    drop((ctrl, queue));
    let (ctrl, queue) = replay_host(&dir, &local, &secrets, &tray, true, 64_000);
    ctrl.sync_saved_remote(Some(remote));
    assert!(ctrl.flush_due_queue(t + 4999).await.unwrap().is_none());
    *state.next_status.lock().unwrap() = Some((503, "recording_disabled"));
    assert_eq!(ctrl.flush_due_queue(t + 5000).await.unwrap().unwrap().remaining, 1);
    assert_eq!(ctrl.flush_due_queue(t + 15000).await.unwrap().unwrap().uploaded, 1);
    assert_eq!(ctrl.active_target(), Some(local));
    assert_eq!(*state.received_ids.lock().unwrap(), vec![id]);
    assert!(ctrl.flush_due_queue(t + 15001).await.unwrap().is_none());
    drop((ctrl, queue));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn stopped_host_replays_existing_and_new_pending_rows_in_order() {
    let dir = temp_dir("host-replay");
    let due = now_ms() + 1_000;
    let state = MockServerState {
        instance_id: Arc::new(Mutex::new("original".into())),
        header_instance_id: Arc::new(Mutex::new("original".into())),
        uploads: Arc::new(AtomicUsize::new(0)),
        next_status: Arc::new(Mutex::new(None)),
        received_ids: Arc::new(Mutex::new(Vec::new())),
    };
    let url = spawn_mock_server(state.clone()).await;
    let target = make_target(&url, "original", "key", "ref");
    let secrets = Arc::new(InMemorySecretStore::default());
    secrets.set("ref", "key").unwrap();
    let tray = Arc::new(InMemoryTray::default());
    let open = |enabled| replay_host(&dir, &target, &secrets, &tray, enabled, 64_000);
    let ids = [
        generate_recording_id(),
        generate_recording_id(),
        generate_recording_id(),
    ];
    {
        let (_, queue) = open(true);
        queue
            .enqueue(&target, "s", &ids[0], due - 100, &[1; 320], due)
            .unwrap();
        // Already-retained audio must keep its binding and block newer rows until due.
        rusqlite::Connection::open(dir.join("queue.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE queue_items SET state='retryable', next_retry_at_ms=?",
                [due],
            )
            .unwrap();
        for (n, id) in ids.iter().enumerate().skip(1) {
            queue
                .enqueue(&target, "s", id, due - 100 + n as i64, &[1; 320], due)
                .unwrap();
        }
        assert_eq!(queue.status().unwrap().pending, 3);
    }
    {
        let (ctrl, _) = open(false);
        assert!(ctrl.flush_due_queue(due).await.unwrap().is_none());
    }
    let (ctrl, queue) = open(true);
    assert!(!ctrl.is_recording_active());
    assert!(ctrl.flush_due_queue(due - 1).await.unwrap().is_none());
    secrets.set("other", "different").unwrap();
    let rotated = make_target(&url, "original", "different", "other");
    ctrl.set_target(rotated.clone()).unwrap();
    let status = ctrl.snapshot().unwrap().queue;
    assert_eq!(
        (status.current_outstanding, status.total_outstanding),
        (0, 3)
    );
    assert_eq!(tray.last_state().unwrap().pending_uploads, 0);
    assert!(ctrl.flush_due_queue(due).await.unwrap().is_none());
    let fresh = generate_recording_id();
    queue
        .enqueue(&rotated, "s", &fresh, due, &[2; 320], due)
        .unwrap();
    let status = ctrl.snapshot().unwrap().queue;
    assert_eq!(
        (status.current_outstanding, status.total_outstanding),
        (1, 4)
    );
    let out = ctrl.flush_due_queue(due).await.unwrap().unwrap();
    assert_eq!((out.uploaded, out.remaining), (1, 0));
    assert_eq!(state.received_ids.lock().unwrap().pop(), Some(fresh));
    assert_eq!(state.uploads.swap(0, Ordering::SeqCst), 1);
    ctrl.set_target(target.clone()).unwrap();
    let status = ctrl.snapshot().unwrap().queue;
    assert_eq!(
        (status.current_outstanding, status.total_outstanding),
        (3, 3)
    );
    assert_eq!(state.uploads.load(Ordering::SeqCst), 0);
    assert_eq!(tray.last_state().unwrap().pending_uploads, 3);
    secrets.delete("ref").unwrap();
    let out = ctrl.flush_due_queue(due + 1).await.unwrap().unwrap();
    assert_eq!(out.paused_reason, Some(QueuePauseReason::MissingCredential));
    secrets.set("ref", "key").unwrap();
    assert!(ctrl.flush_due_queue(due + 2).await.unwrap().is_none());
    queue.clear_pause();
    *state.next_status.lock().unwrap() = Some((503, "recording_paused"));
    let out = ctrl.flush_due_queue(due + 3).await.unwrap().unwrap();
    assert_eq!(out.paused_reason, Some(QueuePauseReason::RecordingPaused));
    assert!(ctrl.flush_due_queue(due + 4).await.unwrap().is_none());
    *state.next_status.lock().unwrap() = Some((403, "revoked"));
    let out = ctrl.flush_due_queue(due + 5_003).await.unwrap().unwrap();
    assert_eq!(out.paused_reason, Some(QueuePauseReason::Forbidden));
    assert!(ctrl.flush_due_queue(due + 300_000).await.unwrap().is_none());
    assert_eq!(state.uploads.load(Ordering::SeqCst), 2);
    queue.clear_pause();
    queue.pause(QueuePauseReason::RecordingPaused, "manual pause");
    assert!(ctrl.flush_due_queue(due + 300_001).await.unwrap().is_none());
    queue.clear_pause();
    assert_eq!(
        ctrl.flush_due_queue(due + 300_002)
            .await
            .unwrap()
            .unwrap()
            .uploaded,
        3
    );
    assert!(ctrl.flush_due_queue(due + 300_003).await.unwrap().is_none());
    assert_eq!(*state.received_ids.lock().unwrap(), ids);
    assert_eq!(tray.last_state().unwrap().pending_uploads, 0);
}

#[tokio::test]
async fn retained_quota_counts_all_states_and_refuses_capture_until_confirmed_release() {
    let dir = temp_dir("retained-limit");
    let state = MockServerState {
        instance_id: Arc::new(Mutex::new("inst".into())),
        header_instance_id: Arc::new(Mutex::new("inst".into())),
        uploads: Arc::new(AtomicUsize::new(0)),
        next_status: Arc::new(Mutex::new(Some((413, "too_large")))),
        received_ids: Arc::new(Mutex::new(Vec::new())),
    };
    let url = spawn_mock_server(state.clone()).await;
    let target = make_target(&url, "inst", "key", "ref");
    let secrets = Arc::new(InMemorySecretStore::default());
    secrets.set("ref", "key").unwrap();
    let tray = Arc::new(InMemoryTray::default());
    let open = || replay_host(&dir, &target, &secrets, &tray, true, 32_000);
    let t = now_ms();
    let id = generate_recording_id();
    {
        let (ctrl, queue) = open();
        queue
            .enqueue(&target, "s", &id, t, &[5; 16_000], t)
            .unwrap();
        assert_eq!(ctrl.flush_queue(t).await.unwrap().failed_archived, 1);
        assert!(queue.status().unwrap().last_error.is_some());
        *state.next_status.lock().unwrap() = Some((413, "too_large"));
        queue
            .enqueue(&target, "s", &generate_recording_id(), t, &[4; 16_000], t)
            .unwrap();
        assert_eq!(ctrl.flush_queue(t).await.unwrap().failed_archived, 1);
        let pending = generate_recording_id();
        let enqueue = |size| queue.enqueue(&target, "s", &pending, t, &vec![3; size], t);
        enqueue(32_000).unwrap();
        enqueue(32_000).unwrap();
        let db = rusqlite::Connection::open(dir.join("queue.sqlite3")).unwrap();
        db.execute(
            "UPDATE queue_items SET state='writing' WHERE recording_id=?",
            [&pending],
        )
        .unwrap();
        assert!(matches!(
            queue.enqueue(&target, "s", &generate_recording_id(), t, &[1; 2], t),
            Err(QueueError::QueueFull)
        ));
    }
    let (ctrl, queue) = open();
    let status = queue.status().unwrap();
    assert_eq!(
        (status.retained_bytes, status.max_retained_bytes),
        (64_000, 64_000)
    );
    assert_eq!((status.pending, status.failed), (1, 2));
    assert!(ctrl
        .start_recording()
        .unwrap_err()
        .to_string()
        .contains("留存空间不足"));
    assert!(!ctrl.is_recording_active());
    assert_eq!(ctrl.flush_due_queue(t).await.unwrap().unwrap().uploaded, 1);
    assert_eq!(queue.status().unwrap().retained_bytes, 32_000);
    ctrl.start_recording().unwrap();
    assert!(ctrl
        .pump_capture(now_ms())
        .unwrap_err()
        .to_string()
        .contains("留存空间不足"));
    assert!(!ctrl.is_recording_active());
    assert!(ctrl.snapshot().unwrap().recording.paused);
    assert_eq!(queue.status().unwrap().retained_bytes, 64_000);
    assert_eq!(
        std::fs::read(dir.join("failed").join(format!("{t}-{id}.pcm"))).unwrap(),
        vec![5; 16_000]
    );
}

#[test]
fn two_queue_connections_cannot_reserve_the_same_retained_space() {
    let dir = temp_dir("atomic-quota");
    let target = make_target("http://127.0.0.1:19991", "A", "key", "ref");
    let mut cfg = QueueConfig::new(&dir);
    cfg.max_bytes = 640;
    let first = RecordingQueue::open(cfg.clone()).unwrap();
    let second = RecordingQueue::open(cfg).unwrap();
    let t = now_ms();
    for len in [640, 320] {
        first
            .enqueue(&target, "s", &generate_recording_id(), t, &vec![7; len], t)
            .unwrap();
        rusqlite::Connection::open(dir.join("queue.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE queue_items SET state='failed' WHERE state='pending'",
                [],
            )
            .unwrap();
    }
    let barrier = std::sync::Barrier::new(2);
    let attempt = |q: &RecordingQueue| {
        barrier.wait();
        match q.enqueue(&target, "s", &generate_recording_id(), t, &[2; 320], t) {
            Ok(_) => 1,
            Err(QueueError::QueueFull) => 0,
            Err(err) => panic!("{err}"),
        }
    };
    std::thread::scope(|scope| {
        let handle = scope.spawn(|| attempt(&first));
        assert_eq!(attempt(&second) + handle.join().unwrap(), 1);
    });
    assert_eq!(second.status().unwrap().retained_bytes, 1280);
}

#[tokio::test]
async fn pending_delete_races_with_upload_across_connections() {
    let dir = temp_dir("pending-race");
    let host = RecordingQueue::open(QueueConfig::new(&dir)).unwrap();
    let cli = RecordingQueue::open(QueueConfig::new(&dir)).unwrap();
    let secrets = InMemorySecretStore::default();
    secrets.set("ref", "secret").unwrap();
    let sending = Arc::new(tokio::sync::Notify::new());
    let finish = Arc::new(tokio::sync::Notify::new());
    let app = Router::new()
        .route(
            "/api/instance",
            get(|| async { Json(json!({"instance_id":"inst"})) }),
        )
        .route(
            "/api/recordings",
            post({
                let sending = sending.clone();
                let finish = finish.clone();
                move || {
                    let finish = finish.clone();
                    sending.notify_one();
                    async move {
                        finish.notified().await;
                        StatusCode::NO_CONTENT
                    }
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let target = make_target(&url, "inst", "secret", "ref");
    let now = now_ms();
    let id = generate_recording_id();
    let item = host
        .enqueue(&target, "s", &id, now, &[1; 320], now)
        .unwrap();
    let (sent, ()) = tokio::join!(cli.flush_for_target(&target, &secrets, now), async {
        tokio::time::timeout(std::time::Duration::from_secs(5), sending.notified())
            .await
            .unwrap();
        assert!(matches!(host.discard_pending(&item), Err(QueueError::Busy)));
        assert!(dir.join("clips").join(&item.file_rel_path).exists());
        finish.notify_one();
    });
    assert_eq!(sent.unwrap().uploaded, 1);
    assert!(matches!(
        host.discard_pending(&item),
        Err(QueueError::Changed)
    ));
    let replay = host
        .enqueue(&target, "s", &id, now, &[1; 320], now + 1000)
        .unwrap();
    assert!(matches!(
        host.discard_pending(&item),
        Err(QueueError::Changed)
    ));
    host.discard_pending(&replay).unwrap();
    assert_eq!(
        cli.flush_for_target(&target, &secrets, now)
            .await
            .unwrap()
            .uploaded,
        0
    );
    server.abort();
    drop((host, cli));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn timer_replays_original_audio_after_source_and_global_pauses() {
    let dir = temp_dir("intake-pause");
    let paused = Arc::new(Mutex::new(Some("a")));
    let accepted = Arc::new(Mutex::new(Vec::new()));
    let attempts = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/api/instance",
            get(|| async { Json(json!({"instance_id": "center"})) }),
        )
        .route(
            "/api/recordings",
            post({
                let paused = paused.clone();
                let accepted = accepted.clone();
                let attempts = attempts.clone();
                move |headers: HeaderMap, pcm: Bytes| async move {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    let source = headers["x-device-id"].to_str().unwrap();
                    if paused
                        .lock()
                        .unwrap()
                        .is_some_and(|p| p == "*" || p == source)
                    {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({"code": "recording_paused", "retry": false})),
                        )
                            .into_response();
                    }
                    accepted.lock().unwrap().push((
                        source.to_owned(),
                        headers["recording-id"].to_str().unwrap().to_owned(),
                        pcm.to_vec(),
                    ));
                    StatusCode::NO_CONTENT.into_response()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let t = now_ms();
    let host = |name: &str| {
        let secrets = Arc::new(InMemorySecretStore::default());
        secrets.set("ref", name).unwrap();
        let mut target = make_target(&url, "center", name, "ref");
        target.device_name = name.into();
        let (ctrl, queue) = replay_host(
            &dir.join(name),
            &target,
            &secrets,
            &Arc::new(InMemoryTray::default()),
            true,
            64_000,
        );
        let enqueue = move |sample| {
            let id = generate_recording_id();
            let pcm = vec![sample; 320];
            queue
                .enqueue(&target, "s", &id, t + sample as i64 - 10, &pcm, t)
                .unwrap();
            (target.device_name.clone(), id, pcm)
        };
        (ctrl, enqueue)
    };
    let (a, enqueue_a) = host("a");
    let (b, enqueue_b) = host("b");
    let a1 = enqueue_a(1);
    let a2 = enqueue_a(2);
    let b1 = enqueue_b(3);
    assert_eq!(a.flush_due_queue(t).await.unwrap().unwrap().remaining, 2);
    assert_eq!(b.flush_due_queue(t).await.unwrap().unwrap().uploaded, 1);
    assert!(a.flush_due_queue(t + 4_999).await.unwrap().is_none());
    assert_eq!(attempts.load(Ordering::SeqCst), 2);

    *paused.lock().unwrap() = None;
    assert_eq!(
        a.flush_due_queue(t + 5_000)
            .await
            .unwrap()
            .unwrap()
            .uploaded,
        2
    );

    *paused.lock().unwrap() = Some("*");
    let a3 = enqueue_a(5);
    let b2 = enqueue_b(4);
    for ctrl in [&a, &b] {
        for (tick, delay) in [(6_000, 5_000), (11_000, 10_000)] {
            let out = ctrl.flush_due_queue(t + tick).await.unwrap().unwrap();
            assert_eq!(
                (out.uploaded, out.remaining, out.failed_archived),
                (0, 1, 0)
            );
            assert!(ctrl
                .flush_due_queue(t + tick + delay - 1)
                .await
                .unwrap()
                .is_none());
        }
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 8);

    *paused.lock().unwrap() = None;
    for ctrl in [&a, &b] {
        let out = ctrl.flush_due_queue(t + 21_000).await.unwrap().unwrap();
        assert_eq!((out.uploaded, out.remaining), (1, 0));
        assert!(ctrl.flush_due_queue(t + 321_000).await.unwrap().is_none());
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 10);
    assert_eq!(*accepted.lock().unwrap(), [b1, a1, a2, a3, b2]);
    // Both closures and controllers hold the SQLite queues open on Windows.
    drop((enqueue_a, enqueue_b, a, b));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn manual_pause_resume_stop_flushes_bound_tail_after_restart() {
    let dir = temp_dir("manual-flush");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let received = seen.clone();
    let app = Router::new()
        .route(
            "/api/instance",
            get(|| async { Json(json!({"instance_id":"original"})) }),
        )
        .route(
            "/api/recordings",
            post(move |headers: HeaderMap, body: Bytes| async move {
                received
                    .lock()
                    .unwrap()
                    .push((body.len(), headers.contains_key("recording-flush")));
                StatusCode::NO_CONTENT
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let target = make_target(&url, "original", "key", "ref");
    let secrets = Arc::new(InMemorySecretStore::default());
    secrets.set("ref", "key").unwrap();
    let tray = Arc::new(InMemoryTray::default());
    let now = now_ms();
    {
        let mut cfg = DesktopConfig::new(dir.clone(), free_port());
        cfg.active_target = Some(target.clone());
        let queue = Arc::new(RecordingQueue::open(QueueConfig::new(&dir)).unwrap());
        let ctrl = DesktopController::new(
            cfg,
            queue.clone(),
            secrets.clone(),
            Arc::new(InMemoryAutostart::default()),
            tray.clone(),
            Arc::new(InMemoryDeviceMonitor::default()),
            Arc::new(InMemoryPermissions::default()),
            Box::new(DeterministicTestSource::sine_wave(
                "mic", 16000, 1, 200, 440.0, now,
            )),
        );
        ctrl.start_recording().unwrap();
        assert_eq!(ctrl.pause_recording(now + 200).unwrap(), 1);
        assert!(ctrl.snapshot().unwrap().recording.paused);
        ctrl.start_recording().unwrap();
        assert_eq!(ctrl.stop_recording(now + 300).unwrap(), 0);
        ctrl.stop_recording(now + 400).unwrap();
        assert_eq!(queue.list_pending().unwrap().len(), 2);
    }
    let (ctrl, _) = replay_host(&dir, &target, &secrets, &tray, true, 64000);
    ctrl.flush_due_queue(now + 1000).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![(6400, true), (0, true)]);
    drop(ctrl);
    std::fs::remove_dir_all(dir).unwrap();
}
