use memobaton_desktop_core::*;
use serde_json::{json, Value};
use std::sync::Arc;

fn fixture(
    url: &str,
    id: &str,
    token: &str,
) -> (
    DesktopController,
    TargetBinding,
    DeterministicTestSource,
    InMemorySecretStore,
    std::path::PathBuf,
) {
    let root = std::env::temp_dir().join(format!("desktop-voice-{}", generate_recording_id()));
    let mut cfg = DesktopConfig::new(root.clone(), 0);
    let target = TargetBinding {
        mode: TargetMode::Remote,
        managed_local: false,
        server_url: url.into(),
        instance_id: id.into(),
        credential_fingerprint: credential_fingerprint(token),
        device_name: "desktop".into(),
        recording_secret_ref: "rec".into(),
        console_secret_ref: None,
        hub_name: None,
    };
    cfg.active_target = Some(target.clone());
    cfg.local_server_enabled = false;
    let secrets = InMemorySecretStore::default();
    secrets.set("rec", token).unwrap();
    let mic = tone(250);
    let controller = DesktopController::new(
        cfg,
        Arc::new(RecordingQueue::open(QueueConfig::new(&root)).unwrap()),
        Arc::new(secrets.clone()),
        Arc::new(InMemoryAutostart::default()),
        Arc::new(InMemoryTray::default()),
        Arc::new(InMemoryDeviceMonitor::default()),
        Arc::new(InMemoryPermissions::default()),
        Box::new(mic.clone()),
    );
    (controller, target, mic, secrets, root)
}
fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
fn tone(ms: u32) -> DeterministicTestSource {
    DeterministicTestSource::sine_wave("test", 16000, 1, ms, 330., now())
}

#[test]
fn sample_resume_cancel_pause_and_short_audio() {
    let (c, t, daily, _, root) = fixture("http://127.0.0.1:1", "test", "key");
    c.start_recording().unwrap();
    c.pump_capture(now()).unwrap();
    assert!(c.snapshot().unwrap().recording.level > 0);
    let sample = tone(4000);
    for keep in [true, false] {
        let capture = voice::Capture::start(&c, &t, Box::new(sample.clone()), now()).unwrap();
        assert!(!daily.stats().handle_held && sample.stats().handle_held);
        assert!(c.snapshot().unwrap().recording.voice_active);
        assert!(c.start_recording().is_err());
        assert_eq!(capture.finish(keep, true).unwrap().is_some(), keep);
        assert!(daily.stats().handle_held && !sample.stats().handle_held);
    }
    let short = voice::Capture::start(&c, &t, Box::new(tone(1500)), now()).unwrap();
    assert!(short.finish(true, true).is_err());
    assert!(daily.stats().handle_held);
    c.pause_recording(now()).unwrap();
    let paused = voice::Capture::start(&c, &t, Box::new(tone(4000)), now()).unwrap();
    paused.finish(false, true).unwrap();
    assert!(c.snapshot().unwrap().recording.paused);
    assert!(!daily.stats().handle_held);
    c.stop_recording(now()).unwrap();
    assert!(!c.snapshot().unwrap().recording.paused);
    assert_eq!(c.snapshot().unwrap().queue.pending_bytes, 8000);
    assert!(!c.is_local_server_running());
    drop(c);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn missing_receipt_or_wrong_target_never_succeeds() {
    use axum::{routing::get, Json, Router};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/api/instance",
            get(|| async { Json(json!({"instance_id":"A"})) }),
        )
        .route(
            "/api/recordings/voice-sample",
            get(|| async { Json(json!({"sample_text":"服务端朗读内容"})) }).post(|| async {
                Json(json!({"ok":true,"recording_id":"wrong","pending_id":"unrelated"}))
            }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let (c, t, _, keys, root) = fixture(&url, "A", "token");
    assert_eq!(voice::passage(&t, &keys).await, "服务端朗读内容");
    let sample = voice::Capture::start(&c, &t, Box::new(tone(4000)), now())
        .unwrap()
        .finish(true, true)
        .unwrap()
        .unwrap();
    assert!(sample
        .upload(Some(&t), &keys)
        .await
        .unwrap_err()
        .contains("回执"));
    let mut other = t.clone();
    other.instance_id = "B".into();
    c.switch_target(other.clone(), now()).unwrap();
    assert!(sample
        .upload(c.active_target().as_ref(), &keys)
        .await
        .unwrap_err()
        .contains("目标"));
    assert_eq!(voice::passage(&other, &keys).await, voice::FALLBACK);
    keys.set("rec", "changed").unwrap();
    assert!(sample
        .upload(Some(&t), &keys)
        .await
        .unwrap_err()
        .contains("授权"));
    task.abort();
    drop(c);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn live_core_pending_replay_preview_and_reject() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/debug/memobaton-server");
    if !path.is_file() {
        eprintln!("skipped: build memobaton-server first");
        return;
    }
    pending_round_trip(path, false).await;
}

#[tokio::test]
#[ignore = "uses the actual microphone and a packaged loopback server"]
async fn hardware_voice_during_daily_capture() {
    let path = std::env::var_os("MEMOBATON_TEST_SERVER").expect("specify the packaged server");
    pending_round_trip(std::fs::canonicalize(path).unwrap(), true).await;
}

async fn pending_round_trip(path: std::path::PathBuf, hardware: bool) {
    let dir = std::env::temp_dir().join(format!("desktop-live-{}", generate_recording_id()));
    let keys = pair_local_cli(&path, &dir, None, None).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let server = LocalServerManager::new();
    let status = server
        .start(LocalServerConfig {
            binary_path: path,
            data_dir: dir.clone(),
            host: "127.0.0.1".into(),
            port,
            require_token: true,
            web_dir: None,
            desktop_control_url: None,
            desktop_control_token_file: None,
        })
        .await
        .unwrap();
    let url = status.url.unwrap();
    let client = reqwest::Client::new();
    let owner = keys.console_token.expose();
    let link:Value=client.post(format!("{url}/api/admin/pairing-links")).bearer_auth(owner).header("x-memobaton-admin","1").json(&json!({"purpose":"desktop_recorder","name":"desktop-test","ttl_secs":300,"base_url":format!("{url}/pair")})).send().await.unwrap().json().await.unwrap();
    let device = claim_pairing_link(link["url"].as_str().unwrap(), None)
        .await
        .unwrap();
    let token = device.recording_token.expose();
    let (c, t, _, secrets, root) = fixture(&url, &keys.instance_id, token);
    assert_eq!(voice::connection(&t, &secrets).await, "已连接");
    let sample = if hardware {
        let mic = || Box::new(CpalCaptureSource::new(None));
        c.replace_microphone(mic()).unwrap();
        c.start_recording().unwrap();
        let check_daily = || {
            std::thread::sleep(std::time::Duration::from_millis(750));
            c.pump_capture(now()).unwrap();
            assert!(c.snapshot().unwrap().recording.captured_ms > 0);
        };
        check_daily();
        let mut saved = None;
        for keep in [false, true] {
            let mut capture = voice::Capture::start(&c, &t, mic(), now()).unwrap();
            assert!(!c.is_recording_active());
            for _ in 0..if keep { 80 } else { 10 } {
                std::thread::sleep(std::time::Duration::from_millis(50));
                capture.pump().unwrap();
            }
            saved = capture.finish(keep, true).unwrap();
            assert_eq!(saved.is_some(), keep);
            check_daily();
        }
        c.stop_recording(now()).unwrap();
        assert!(!c.is_local_server_running());
        saved.unwrap()
    } else {
        voice::Capture::start(&c, &t, Box::new(tone(4000)), now())
            .unwrap()
            .finish(true, true)
            .unwrap()
            .unwrap()
    };
    let id = sample.upload(Some(&t), &secrets).await.unwrap();
    assert_eq!(sample.upload(Some(&t), &secrets).await.unwrap(), id);
    let pending = format!("{url}/api/admin/voiceprint/pending");
    let list: Value = client
        .get(&pending)
        .bearer_auth(owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let row = &list["items"][0];
    assert_eq!(row["id"], id);
    if hardware {
        assert!(row["duration_ms"].as_u64().unwrap() >= 3000);
    } else {
        assert_eq!(row["duration_ms"], 4000);
    }
    assert_eq!(row["source"], device.device_name);
    let audio = format!("{pending}/{id}/audio");
    assert_eq!(
        client
            .get(&audio)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let wav = client
        .get(&audio)
        .bearer_auth(owner)
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let pcm = decode_wav_pcm16_mono_16k(&wav).unwrap();
    if hardware {
        assert!(pcm.len() >= 3 * BYTES_PER_SECOND);
        eprintln!("pending sample restored, {} PCM bytes", pcm.len());
    } else {
        let mut original = tone(4000);
        original.start().unwrap();
        assert_eq!(
            pcm,
            f32_to_pcm16_le(&original.next_frame().unwrap().unwrap().samples)
        );
    }
    let db = rusqlite::Connection::open_with_flags(
        dir.join("memobaton.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    for table in [
        "recording_receipts",
        "audio_transcription_queue",
        "segments",
        "memories",
        "voiceprint_profiles",
    ] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0,
            "{table}"
        );
    }
    drop(db);
    assert_eq!(
        client
            .post(format!("{pending}/{id}"))
            .bearer_auth(owner)
            .header("x-memobaton-admin", "1")
            .json(&json!({"action":"reject"}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        client
            .get(&audio)
            .bearer_auth(owner)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    assert!(sample.upload(Some(&t), &secrets).await.is_err());
    if !hardware {
        client.post(format!("{url}/api/admin/listening/pause"))
            .bearer_auth(owner).header("x-memobaton-admin", "1")
            .json(&json!({"paused":true})).send().await.unwrap().error_for_status().unwrap();
        secrets.set("local:console", owner).unwrap();
        // A remote recorder cannot use the local console even on a loopback test server.
        assert!(sample.upload(Some(&t), &secrets).await.unwrap_err().contains("暂停"));
        let local = TargetBinding {
            mode: TargetMode::Local, managed_local: true,
            console_secret_ref: Some("local:console".into()), ..t.clone()
        };
        c.set_target(local.clone()).unwrap();
        let manual = voice::Capture::start(&c, &local, Box::new(tone(4000)), now()).unwrap()
            .finish(true, true).unwrap().unwrap();
        assert!(manual.upload(Some(&t), &secrets).await.is_err());
        assert!(manual.upload(Some(&local), &secrets).await.is_ok());
        assert_eq!(client.get(format!("{url}/api/recordings/status"))
            .bearer_auth(token).send().await.unwrap().status(), 503);
    }
    server.stop().unwrap();
    drop(c);
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(root).unwrap();
}
