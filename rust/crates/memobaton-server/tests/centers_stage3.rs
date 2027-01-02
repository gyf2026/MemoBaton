//! Stage 3 integration tests: V10 (0 raw audio bytes in exchange), V11 (range playback & explicit copy),
//! V13 (group recorder endpoints), V14 (ASR delegate & temp cleanup), V15 (status & Agent audio block),
//! and V16 (remote capture control opt-in & offline non-queueing).

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use memobaton_core::asr::MockAsrProvider;
use memobaton_core::audio::encode_wav;
use memobaton_core::store::mint_token;
use memobaton_server::api::centers::{process_pcm_with_delegate, run_exchange_pass};
use memobaton_server::{api::build_router, AppState, ServerConfig};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tower::ServiceExt;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(label: &str) -> PathBuf {
    let mut b = [0u8; 6];
    SystemRandom::new().fill(&mut b).unwrap();
    let d = std::env::temp_dir().join(format!(
        "memobaton-c3-{label}-{}-{}",
        std::process::id(),
        hex::encode(b)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn spawn_hub_with_mock_asr(dir: PathBuf, text: &str) -> (Arc<AppState>, Router, String) {
    let cfg = ServerConfig {
        data_dir: dir,
        host: "127.0.0.1".into(),
        port: 0,
        require_token: true,
        ..Default::default()
    };
    let asr = Arc::new(MockAsrProvider::new(text));
    let st = AppState::new_with_asr(&cfg, asr).unwrap();
    let tok = mint_token();
    st.store
        .create_token_with_sources("owner", &tok, &["owner"], "cli", "test", "Owner", None)
        .unwrap();
    let app = build_router(Arc::clone(&st));
    (st, app, tok)
}

async fn bind_app(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), task)
}

async fn run_json(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, val)
}

#[tokio::test]
async fn stage_3_v10_v11_v13_v14_v15_v16() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("s3");
    let (state_a, app_a, tok_a) = spawn_hub_with_mock_asr(root.join("a"), "delegated-transcript");
    let (state_b, app_b, tok_b) = spawn_hub_with_mock_asr(root.join("b"), "local-transcript");
    let (url_a, task_a) = bind_app(app_a.clone()).await;

    let (_, inv) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/invites")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "base_url": url_a, "display_name": "PC A" }).to_string()))
            .unwrap(),
    )
    .await;
    let inv_url = inv["url"].as_str().unwrap();
    let (st, joined) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": inv_url, "display_name": "Phone B" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let member_a_on_b = joined["member"]["member_id"].as_str().unwrap().to_string();

    // Seed a real WAV recording + transcript segment on Hub A.
    let pcm = vec![0u8; 3200]; // 0.1s synthetic PCM16
    let wav = encode_wav(&pcm);
    std::fs::create_dir_all(&state_a.store.audio_dir).unwrap();
    let wav_name = "sample-a.wav";
    std::fs::write(state_a.store.audio_dir.join(wav_name), &wav).unwrap();
    let audio_id: i64 = state_a
        .store
        .with_conn_mut(|c| {
            c.execute("INSERT INTO sources(name, kind) VALUES ('mic-a', 'mic')", [])?;
            c.execute(
                "INSERT INTO audio(source_id, path, started_at, duration_s)
                 VALUES ((SELECT id FROM sources WHERE name='mic-a'), ?1, '2027-01-01T10:00:00Z', 0.1)",
                [wav_name],
            )?;
            let aid = c.last_insert_rowid();
            c.execute(
                "INSERT INTO segments(source_id, audio_id, started_at, ended_at, text)
                 VALUES ((SELECT id FROM sources WHERE name='mic-a'), ?1, '2027-01-01T10:00:00Z', '2027-01-01T10:00:01Z', 'hello from PC A')",
                [aid],
            )?;
            Ok(aid)
        })
        .unwrap();

    // --- V10: Sync transcript metadata to B; verify 0 WAV bytes stored on B and 0 ASR queue entries ---
    let _ = run_exchange_pass(&state_b).await;
    let b_seg: (i64, Option<i64>, String) = state_b
        .store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT id, audio_id, text FROM segments LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?)
        })
        .unwrap();
    assert!(b_seg.1.is_none(), "synced segment must NOT attach local audio_id");
    assert_eq!(b_seg.2, "hello from PC A");
    let b_asr_q: i64 = state_b
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM audio_transcription_queue", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(b_asr_q, 0, "synced transcript must NEVER be queued for re-transcription");
    assert!(!state_b.store.audio_dir.join(wav_name).exists(), "no raw WAV copied during normal sync");

    // --- V11 (Range Playback) & V15 (Agent blocked from audio) ---
    let seg_resp = app_b
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/segments/{}/audio", b_seg.0))
                .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
                .header("range", "bytes=0-99")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(seg_resp.status(), StatusCode::PARTIAL_CONTENT);
    let range_bytes = seg_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(range_bytes.len(), 100);
    assert_eq!(&range_bytes[..], &wav[..100]);

    let agent_tok = mint_token();
    state_b
        .store
        .create_token_with_sources("agent1", &agent_tok, &["activity:read", "transcript:read"], "agent", "test", "Agent", None)
        .unwrap();
    let agent_audio = app_b
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/segments/{}/audio", b_seg.0))
                .header(header::AUTHORIZATION, format!("Bearer {agent_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(agent_audio.status(), StatusCode::FORBIDDEN);

    // --- V11 (Explicit archive copy with dedup) ---
    let (st, copy1) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/media/copy")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "target_member_id": memobaton_core::centers::list_members(&state_a.store).unwrap()[0].member_id,
                    "audio_ids": [audio_id]
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    // Wait: B has no listener in this test so test media copy B -> A direction using B's seed WAV.
    let _ = (st, copy1);
    std::fs::create_dir_all(&state_b.store.audio_dir).unwrap();
    std::fs::write(state_b.store.audio_dir.join("sample-b.wav"), &wav).unwrap();
    let audio_b_id: i64 = state_b
        .store
        .with_conn_mut(|c| {
            c.execute("INSERT INTO sources(name, kind) VALUES ('mic-b', 'mic')", [])?;
            c.execute(
                "INSERT INTO audio(source_id, path, started_at, duration_s)
                 VALUES ((SELECT id FROM sources WHERE name='mic-b'), 'sample-b.wav', '2027-01-01T11:00:00Z', 0.1)",
                [],
            )?;
            Ok(c.last_insert_rowid())
        })
        .unwrap();
    let (st, c1) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/media/copy")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "target_member_id": member_a_on_b, "audio_ids": [audio_b_id] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(c1["results"][0]["ok"], true);
    assert_eq!(c1["results"][0]["deduplicated"], false);
    // Repeat copy is deduplicated!
    let (_, c2) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/media/copy")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "target_member_id": member_a_on_b, "audio_ids": [audio_b_id] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(c2["results"][0]["deduplicated"], true);

    // --- V13: Recorder endpoints scoped to group:upload vs single-hub ---
    let single_rec_tok = mint_token();
    state_b
        .store
        .create_token_with_sources("rec-single", &single_rec_tok, &["transcript:write"], "recorder", "test", "Single", None)
        .unwrap();
    let (_, ep_single) = run_json(
        &app_b,
        Request::builder()
            .uri("/api/recordings/endpoints")
            .header(header::AUTHORIZATION, format!("Bearer {single_rec_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(ep_single["endpoints"].as_array().unwrap().len(), 1);

    let group_rec_tok = mint_token();
    state_b
        .store
        .create_token_with_sources("rec-group", &group_rec_tok, &["transcript:write", "group:upload"], "recorder", "test", "Group", None)
        .unwrap();
    let (_, ep_group) = run_json(
        &app_b,
        Request::builder()
            .uri("/api/recordings/endpoints")
            .header(header::AUTHORIZATION, format!("Bearer {group_rec_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(ep_group["endpoints"].as_array().unwrap().len(), 2);

    // --- V14: Designated ASR delegate + temp cleanup + asr_disabled ---
    let (st, _) = run_json(
        &app_b,
        Request::builder()
            .method("PUT")
            .uri("/api/admin/centers/asr-delegate")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "target_member_id": member_a_on_b, "fallback_local": false, "asr_disabled": false }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    // Enable transcription plugin on processor A (default_enabled is false until user turns it on).
    let _ = state_a.plugins.enable("transcription");
    let utts = process_pcm_with_delegate(&state_b, pcm.clone(), None).await.unwrap();
    assert_eq!(utts[0].text, "delegated-transcript");
    // Delegated ASR must run in memory without creating temp PCM files on disk.
    assert!(
        !state_a.data_dir.join(".tmp-asr-delegate").exists(),
        "processor must not create .tmp-asr-delegate directory"
    );

    // Disabled ASR returns immediately without calling local or remote provider.
    let _ = run_json(
        &app_b,
        Request::builder()
            .method("PUT")
            .uri("/api/admin/centers/asr-delegate")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "target_member_id": member_a_on_b, "fallback_local": false, "asr_disabled": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(process_pcm_with_delegate(&state_b, pcm.clone(), None).await.unwrap_err(), "asr_disabled");

    // --- V16: Remote capture control denied by default; offline never queues ---
    let (st, _) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/centers/members/{member_a_on_b}/capture-control"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "action": "start" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    task_a.abort();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let (st_off, _) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/centers/members/{member_a_on_b}/capture-control"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "action": "start" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_off, StatusCode::SERVICE_UNAVAILABLE);

    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}

#[derive(Debug, Default)]
struct UnavailableMockAsr;

impl memobaton_core::asr::AsrProvider for UnavailableMockAsr {
    fn id(&self) -> &'static str {
        "asr.unavailable_mock"
    }
    fn is_available(&self) -> bool {
        false
    }
    fn is_loaded(&self) -> bool {
        false
    }
    fn load(&self) -> Result<(), memobaton_core::asr::AsrError> {
        Err(memobaton_core::asr::AsrError {
            code: memobaton_core::asr::AsrErrorCode::Unavailable,
            message: "no local model".into(),
        })
    }
    fn unload(&self) {}
    fn transcribe(
        &self,
        _req: &memobaton_core::asr::AsrRequest,
        _cancel: &memobaton_core::asr::AsrCancelToken,
    ) -> Result<Vec<memobaton_core::asr::AsrUtterance>, memobaton_core::asr::AsrError> {
        Err(memobaton_core::asr::AsrError {
            code: memobaton_core::asr::AsrErrorCode::Unavailable,
            message: "no local model".into(),
        })
    }
}

#[tokio::test]
async fn batch_3b_3c_3d_real_playback_worker_and_host_control() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("b3all");

    // --- 3D: Mock loopback host control server matching desktop & Android contract ---
    let ctrl_token = "android_ctrl_secret_token_0123456789";
    let ctrl_tok_file = root.join(".android-control-token");
    std::fs::write(&ctrl_tok_file, ctrl_token).unwrap();
    let recorded_actions: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let ctrl_actions = Arc::clone(&recorded_actions);
    let ctrl_app = Router::new()
        .route(
            "/control/status",
            axum::routing::get(|| async move {
                axum::Json(json!({
                    "ok": true,
                    "snapshot": {
                        "recording": { "active": true, "state": "recording" },
                        "queue": { "pending": 3 }
                    }
                }))
            }),
        )
        .route(
            "/control/record",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
                let acts = Arc::clone(&ctrl_actions);
                async move {
                    if let Some(a) = body["action"].as_str() {
                        acts.lock().unwrap().push(a.to_string());
                    }
                    axum::Json(json!({ "ok": true }))
                }
            }),
        );
    let (ctrl_url, ctrl_task) = bind_app(ctrl_app).await;

    // Hub A uses Android-style CAPTURE_CONTROL_* env vars (NOT DESKTOP_CONTROL_*).
    std::env::remove_var("MEMOBATON_DESKTOP_CONTROL_URL");
    std::env::remove_var("MEMOBATON_DESKTOP_CONTROL_TOKEN_FILE");
    std::env::set_var("MEMOBATON_CAPTURE_CONTROL_URL", &ctrl_url);
    std::env::set_var("MEMOBATON_CAPTURE_CONTROL_TOKEN_FILE", &ctrl_tok_file);
    let (state_a, app_a, tok_a) = spawn_hub_with_mock_asr(root.join("a"), "来自Mac的转写");
    std::env::remove_var("MEMOBATON_CAPTURE_CONTROL_URL");
    std::env::remove_var("MEMOBATON_CAPTURE_CONTROL_TOKEN_FILE");

    // Hub B simulates a low-power device with NO local ASR model.
    let cfg_b = ServerConfig {
        data_dir: root.join("b"),
        host: "127.0.0.1".into(),
        port: 0,
        require_token: true,
        ..Default::default()
    };
    let state_b = AppState::new_with_asr(&cfg_b, Arc::new(UnavailableMockAsr)).unwrap();
    let tok_b = mint_token();
    state_b
        .store
        .create_token_with_sources("owner", &tok_b, &["owner"], "cli", "test", "Owner", None)
        .unwrap();
    let app_b = build_router(Arc::clone(&state_b));

    let (url_a, task_a) = bind_app(app_a.clone()).await;
    let (_, inv) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/invites")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "base_url": url_a, "display_name": "Mac A" }).to_string()))
            .unwrap(),
    )
    .await;
    let (st_j, joined) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": inv["url"], "display_name": "Phone B" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_j, StatusCode::OK);
    let member_a_on_b = joined["member"]["member_id"].as_str().unwrap().to_string();

    // --- 3B: Cross-device history reports has_audio=true & remote_audio=true, serves 200 OK full WAV & 206 Range ---
    // Generate 0.5s of 440Hz sine wave so speech_ranges VAD treats it as real audio for 3C worker delegation.
    let pcm: Vec<u8> = (0..8_000)
        .flat_map(|i| {
            let s = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / 16_000.0).sin() * 8_000.0;
            (s as i16).to_le_bytes()
        })
        .collect();
    let wav = encode_wav(&pcm);
    std::fs::create_dir_all(&state_a.store.audio_dir).unwrap();
    std::fs::write(state_a.store.audio_dir.join("hist-a.wav"), &wav).unwrap();
    state_a
        .store
        .with_conn_mut(|c| {
            c.execute("INSERT INTO sources(name, kind) VALUES ('mic-a', 'mic')", [])?;
            c.execute(
                "INSERT INTO audio(source_id, path, started_at, duration_s)
                 VALUES ((SELECT id FROM sources WHERE name='mic-a'), 'hist-a.wav', '2027-01-02T12:00:00Z', 0.5)",
                [],
            )?;
            let aid = c.last_insert_rowid();
            c.execute(
                "INSERT INTO segments(source_id, audio_id, started_at, ended_at, text)
                 VALUES ((SELECT id FROM sources WHERE name='mic-a'), ?1, '2027-01-02T12:00:00Z', '2027-01-02T12:00:01Z', 'cross-device playback')",
                [aid],
            )?;
            Ok(())
        })
        .unwrap();
    let _ = run_exchange_pass(&state_b).await;

    let (st_segs, segs_json) = run_json(
        &app_b,
        Request::builder()
            .uri("/api/segments")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_segs, StatusCode::OK);
    let seg_item = &segs_json["items"][0];
    assert_eq!(seg_item["has_audio"], true, "remote-backed segment must report has_audio=true: {seg_item}");
    assert_eq!(seg_item["remote_audio"], true);
    let seg_b_id = seg_item["id"].as_i64().unwrap();
    assert!(!state_b.store.audio_dir.join("hist-a.wav").exists());

    // Full GET without Range header returns 200 OK with exact WAV bytes.
    let full_resp = app_b
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/segments/{seg_b_id}/audio"))
                .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(full_resp.status(), StatusCode::OK);
    let full_bytes = full_resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(full_bytes.as_ref(), wav.as_slice());

    // --- 3D: Live capture status reflected in GET /api/admin/centers + opted-in remote capture control ---
    let (st_c, centers_b) = run_json(
        &app_b,
        Request::builder()
            .uri("/api/admin/centers")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_c, StatusCode::OK);
    let cap_a = &centers_b["members"][0]["capture_status"];
    assert_eq!(cap_a["capture_host_connected"], true, "expected connected host: {centers_b}");
    assert_eq!(cap_a["capturing"], true);
    assert_eq!(cap_a["pending_upload"], 3);
    // Hub B has no capture host attached, so capture_host_connected must be false (not falsely claiming idle).
    assert_eq!(centers_b["local_capture_status"]["capture_host_connected"], false);

    // Hub A is Android/capture-only host: must NOT claim desktop_host_managed.
    let (st_ca, centers_a) = run_json(
        &app_a,
        Request::builder()
            .uri("/api/admin/centers")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_ca, StatusCode::OK);
    assert_eq!(centers_a["desktop_host_managed"], false, "capture-only host must not report desktop_host_managed");
    assert_eq!(centers_a["local_capture_status"]["capture_host_connected"], true);

    let (st_ua, updates_a) = run_json(
        &app_a,
        Request::builder()
            .uri("/api/admin/updates/status")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_ua, StatusCode::OK);
    assert_eq!(
        updates_a["capabilities"]["desktop_host_managed"], false,
        "updates status must not report desktop_host_managed for capture-only host: {updates_a}"
    );

    // Default denied (403).
    let (st_deny, _) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/centers/members/{member_a_on_b}/capture-control"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "action": "pause" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_deny, StatusCode::FORBIDDEN);

    // Opt in on Hub A -> remote pause/start/stop succeed and reach host control server!
    let (st_pol, _) = run_json(
        &app_a,
        Request::builder()
            .method("PUT")
            .uri("/api/admin/centers/capture-control-policy")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "allow_remote_control": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_pol, StatusCode::OK);
    let (st_ctl, _) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/centers/members/{member_a_on_b}/capture-control"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "action": "pause" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_ctl, StatusCode::OK);
    assert_eq!(*recorded_actions.lock().unwrap(), vec!["pause".to_string()]);

    // --- 3C: Real TranscriptionWorker queue delegation (even with NO local Sherpa model on B!) ---
    // Enable transcription plugin on processor A so it accepts delegated recognition.
    let _ = state_a.plugins.enable("transcription");
    let (st_del, _) = run_json(
        &app_b,
        Request::builder()
            .method("PUT")
            .uri("/api/admin/centers/asr-delegate")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "target_member_id": member_a_on_b,
                "fallback_local": false,
                "asr_disabled": false
            }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_del, StatusCode::OK);

    let rec_tok = mint_token();
    state_b
        .store
        .create_token_with_sources("phone-mic", &rec_tok, &["transcript:write"], "recorder", "test", "PhoneMic", None)
        .unwrap();
    let upload_resp = app_b
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/recordings")
                .header(header::AUTHORIZATION, format!("Bearer {rec_tok}"))
                .header("x-memobaton-instance-id", &state_b.instance_id)
                .header("recording-id", "000000000000000000000101")
                .header("recorded-at-ms", (chrono::Utc::now().timestamp_millis() - 2000).to_string())
                .header("recording-flush", "1")
                .body(Body::from(pcm.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload_resp.status(), StatusCode::NO_CONTENT);

    // Wait for real TranscriptionWorker to drain audio_transcription_queue via delegated Hub A!
    let mut transcribed = false;
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let found: bool = state_b
            .store
            .with_conn(|c| {
                Ok(c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM segments WHERE text LIKE '%来自Mac的转写%')",
                    [],
                    |r| r.get(0),
                )?)
            })
            .unwrap_or(false);
        if found {
            transcribed = true;
            break;
        }
    }
    assert!(transcribed, "real TranscriptionWorker must delegate PCM to Hub A and commit transcript");
    assert!(
        !state_a.data_dir.join(".tmp-asr-delegate").exists(),
        "processor must not create .tmp-asr-delegate directory"
    );

    // Transcription plugin lifecycle on processor A:
    // 1) Disabling mic OR disabling A's own transcription delegate setting MUST NOT block delegated ASR.
    let _ = state_a.plugins.disable("mic");
    assert!(process_pcm_with_delegate(&state_b, pcm.clone(), None).await.is_ok(), "stopped mic must still accept delegated ASR");
    let _ = run_json(
        &app_a,
        Request::builder()
            .method("PUT")
            .uri("/api/admin/centers/asr-delegate")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "target_member_id": null, "fallback_local": false, "asr_disabled": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert!(process_pcm_with_delegate(&state_b, pcm.clone(), None).await.is_ok(), "A's source-side asr_disabled must still accept delegated ASR");
    // 2) Explicitly disabling the transcription plugin on A MUST reject delegated ASR
    //    AND keep queued recordings waiting (NOT permanently failed) until re-enabled.
    let _ = state_a.plugins.disable("transcription");
    assert!(!state_a.plugins.is_enabled("transcription"));
    let disabled_res = process_pcm_with_delegate(&state_b, pcm.clone(), None).await;
    assert!(
        matches!(&disabled_res, Err(e) if e.starts_with("delegate_offline:")),
        "disabled transcription plugin on A must return delegate_offline error, got: {disabled_res:?}"
    );
    let upload_disabled = app_b
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/recordings")
                .header(header::AUTHORIZATION, format!("Bearer {rec_tok}"))
                .header("x-memobaton-instance-id", &state_b.instance_id)
                .header("recording-id", "000000000000000000000103")
                .header("recorded-at-ms", (chrono::Utc::now().timestamp_millis() - 1500).to_string())
                .header("recording-flush", "1")
                .body(Body::from(pcm.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload_disabled.status(), StatusCode::NO_CONTENT);
    let disabled_audio_id: i64 = state_b
        .store
        .with_conn(|c| Ok(c.query_row("SELECT id FROM audio ORDER BY id DESC LIMIT 1", [], |r| r.get(0))?))
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let disabled_failed: bool = state_b
        .store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM transcription_failures WHERE audio_id = ?1)",
                [disabled_audio_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(!disabled_failed, "clip uploaded while peer transcription plugin is disabled must NOT enter transcription_failures");
    let disabled_queued: bool = state_b
        .store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM audio_transcription_queue WHERE audio_id = ?1)",
                [disabled_audio_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(disabled_queued, "clip uploaded while peer transcription plugin is disabled must stay queued");
    // 3) Re-enabling transcription plugin on A restores delegated ASR AND auto-recovers the queued clip.
    let _ = state_a.plugins.enable("transcription");
    assert!(state_a.plugins.is_enabled("transcription"));
    let _ = run_exchange_pass(&state_b).await;
    let mut disabled_recovered = false;
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let has_seg: bool = state_b
            .store
            .with_conn(|c| {
                Ok(c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM segments WHERE audio_id = ?1)",
                    [disabled_audio_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        let still_queued: bool = state_b
            .store
            .with_conn(|c| {
                Ok(c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM audio_transcription_queue WHERE audio_id = ?1)",
                    [disabled_audio_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        if has_seg && !still_queued {
            disabled_recovered = true;
            break;
        }
    }
    assert!(disabled_recovered, "queued clip must transcribe automatically after peer re-enables transcription plugin");
    assert!(process_pcm_with_delegate(&state_b, pcm.clone(), None).await.is_ok(), "re-enabled transcription plugin must accept delegated ASR again");

    // Take Hub A offline -> (1) 3B playback returns 503 holder_offline; (2) 3C keeps clip queued (NOT failed) until A returns.
    task_a.abort();
    tokio::time::sleep(std::time::Duration::from_millis(120)).await;

    let off_audio = app_b
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/segments/{seg_b_id}/audio"))
                .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(off_audio.status(), StatusCode::SERVICE_UNAVAILABLE);

    let upload_off = app_b
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/recordings")
                .header(header::AUTHORIZATION, format!("Bearer {rec_tok}"))
                .header("x-memobaton-instance-id", &state_b.instance_id)
                .header("recording-id", "000000000000000000000102")
                .header("recorded-at-ms", (chrono::Utc::now().timestamp_millis() - 1000).to_string())
                .header("recording-flush", "1")
                .body(Body::from(pcm.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(upload_off.status(), StatusCode::NO_CONTENT);
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let offline_audio_id: i64 = state_b
        .store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT id FROM audio ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    let offline_failed: bool = state_b
        .store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM transcription_failures WHERE audio_id = ?1)",
                [offline_audio_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(
        !offline_failed,
        "offline delegated ASR with fallback_local=false must NOT mark permanent failure (failures={:?}, last_error={:?})",
        state_b.store.failed_transcriptions(),
        state_b.plugins.report().components.get("transcription").and_then(|c| c.last_error.clone()),
    );
    let offline_queued: bool = state_b
        .store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM audio_transcription_queue WHERE audio_id = ?1)",
                [offline_audio_id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(offline_queued, "offline clip must remain queued waiting for Hub A");

    // Re-bind Hub A on a fresh listener, update member address, and trigger exchange to wake worker!
    let (url_a2, task_a2) = bind_app(app_a.clone()).await;
    let _ = memobaton_core::centers::update_member_addresses(&state_b.store, &member_a_on_b, vec![url_a2]);
    let _ = run_exchange_pass(&state_b).await;
    let mut recovered = false;
    for _ in 0..50 {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let still_queued: bool = state_b
            .store
            .with_conn(|c| {
                Ok(c.query_row(
                    "SELECT EXISTS(SELECT 1 FROM audio_transcription_queue WHERE audio_id = ?1)",
                    [offline_audio_id],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        if !still_queued {
            recovered = true;
            break;
        }
    }
    assert!(recovered, "queued clip must transcribe automatically when Hub A returns online");

    task_a2.abort();
    ctrl_task.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}
