use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use chrono::{Duration, Utc};
use http_body_util::BodyExt;
use memobaton_core::audio::MAX_RECORDING_BYTES;
use memobaton_core::plugins::BUILTIN_PLUGIN_IDS;
use memobaton_core::store::SCHEMA_VERSION;
use memobaton_server::{api::build_router, AppState, ServerConfig};
use serde_json::{json, Value};
use std::path::PathBuf;
use tower::ServiceExt;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "memophin-server-test-{}-{}-{}",
        label,
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn send_json(
    router: &axum::Router,
    req: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, headers, val)
}

#[tokio::test]
async fn hub_name_survives_restart_without_changing_grants_or_instance() {
    let dir = temp_dir("hub-name");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        require_token: true,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let instance = state.instance_id.clone();
    for scope in ["owner", "admin", "memory:read", "transcript:write"] {
        state.store.insert_token(scope, scope, &[scope], "console").unwrap();
    }
    let router = build_router(state.clone());
    for (scope, name, expected) in [
        ("owner", "   ", StatusCode::BAD_REQUEST),
        ("owner", "First", StatusCode::OK),
        ("admin", "  家庭  ", StatusCode::OK),
        ("memory:read", "Other", StatusCode::FORBIDDEN),
        ("transcript:write", "Other", StatusCode::FORBIDDEN),
    ] {
        let req = Request::post("/api/admin/hub-name")
            .header("authorization", format!("Bearer {scope}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({"name": name}).to_string())).unwrap();
        assert_eq!(send_json(&router, req).await.0, expected);
    }
    state.plugins.stop_all_workers();
    drop(router);
    drop(state);
    let state = AppState::new(&cfg).unwrap();
    assert_eq!(instance, state.instance_id);
    let router = build_router(state.clone());
    for scope in ["owner", "admin", "memory:read", "transcript:write"] {
        let req = Request::post("/api/context/get_my_permissions")
            .header("authorization", format!("Bearer {scope}"))
            .header("content-type", "application/json")
            .body(Body::from("{}")).unwrap();
        let (status, _, body) = send_json(&router, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["hub_name"], "家庭");
        assert_eq!(body["scopes"], json!([scope]));
    }
    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn status_runtime_and_host_capabilities() {
    let dir = temp_dir("status");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18782,
        require_token: false,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());

    let (status, _, body) = send_json(
        &router,
        Request::get("/api/core/runtime").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["runtime"], "rust");
    assert_eq!(body["schema_version"], SCHEMA_VERSION);
    assert_eq!(body["host"]["runtime"], "rust");
    assert_eq!(body["host"]["features"]["subprocess_python"], false);
    assert!(body["host"]["providers"]["asr.local_sherpa"].is_object());
    assert!(body["host"]["providers"]["asr.remote"].is_object());
    assert!(body["host"]["providers"]["speaker.sherpa"].is_object());
    assert!(body["host"]["providers"]["embedding.native_onnx"].is_object());
    assert!(body["host"]["providers"]["tts.sherpa"].is_object());
    assert!(body["access"].is_object());

    let (st2, _, core) = send_json(
        &router,
        Request::get("/api/core/status").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(core["plugins"].as_array().unwrap().len(), 12);

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn recording_idempotency_conflict_clock_skew_and_too_large() {
    let dir = temp_dir("rec");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18782,
        require_token: false,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());

    let now_ms = Utc::now().timestamp_millis();
    let rec_id = "0123456789abcdef01234567";
    let pcm = vec![1u8; 3200];

    // First upload -> 204
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("recording-id", rec_id)
            .header("recorded-at-ms", now_ms.to_string())
            .body(Body::from(pcm.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(state.store.counts().unwrap().audio, 1);
    assert_eq!(state.store.counts().unwrap().recording_receipts, 1);
    assert_eq!(state.store.counts().unwrap().audio_transcription_queue, 1);

    // Identical replay -> idempotent 204, no duplicate row
    let (st2, _, _) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("recording-id", rec_id)
            .header("recorded-at-ms", now_ms.to_string())
            .body(Body::from(pcm.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st2, StatusCode::NO_CONTENT);
    assert_eq!(state.store.counts().unwrap().audio, 1);

    // Modified PCM with same ID -> 409 recording_conflict
    let mut bad_pcm = pcm.clone();
    bad_pcm[0] = 99;
    let (st3, hdr3, body3) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("recording-id", rec_id)
            .header("recorded-at-ms", now_ms.to_string())
            .body(Body::from(bad_pcm))
            .unwrap(),
    )
    .await;
    assert_eq!(st3, StatusCode::CONFLICT);
    assert_eq!(body3["code"], "recording_conflict");
    assert_eq!(hdr3["x-memobaton-error"], "recording_conflict");

    // Clock skew > 60s gets corrected automatically
    let skewed_now_ms = (Utc::now() + Duration::hours(2)).timestamp_millis();
    let skewed_rec_id = "fedcba9876543210fedcba98";
    let (st4, _, _) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("recording-id", skewed_rec_id)
            .header("recorded-at-ms", (skewed_now_ms - 5_000).to_string())
            .header("device-now-ms", skewed_now_ms.to_string())
            .body(Body::from(pcm.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st4, StatusCode::NO_CONTENT);

    // Too large payload -> 413 recording_too_large
    let (st5, _, body5) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("recording-id", "aaaaaaaaaaaaaaaaaaaaaaaa")
            .header("recorded-at-ms", now_ms.to_string())
            .body(Body::from(vec![0u8; MAX_RECORDING_BYTES + 2]))
            .unwrap(),
    )
    .await;
    assert_eq!(st5, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body5["code"], "recording_too_large");

    // Future timestamp without skew header -> 400 invalid_recording
    let future_ms = (Utc::now() + Duration::hours(1)).timestamp_millis();
    let (st6, _, body6) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("recording-id", "bbbbbbbbbbbbbbbbbbbbbbbb")
            .header("recorded-at-ms", future_ms.to_string())
            .body(Body::from(pcm.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st6, StatusCode::BAD_REQUEST);
    assert_eq!(body6["code"], "invalid_recording");

    // Check WAV file exists and has valid header
    let wav_files: Vec<_> = std::fs::read_dir(dir.join("audio"))
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(wav_files.len(), 2);
    let bytes = std::fs::read(wav_files[0].path()).unwrap();
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    assert_eq!(bytes.len(), 44 + pcm.len());

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn auth_checks_and_plugin_admin_and_restart_recovery() {
    let dir = temp_dir("auth");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18782,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    state
        .store
        .insert_token("owner-tok", "tok_owner", &["owner"], "console")
        .unwrap();
    state
        .store
        .insert_token("rec-tok", "tok_rec", &["transcript:write"], "android")
        .unwrap();
    state
        .store
        .insert_token("read-tok", "tok_read", &["memory:read", "memory:cross_source"], "agent")
        .unwrap();
    state
        .store
        .insert_memory("phone-1", "device", "summary", "验证 Rust 鉴权与搜索接口", None, Utc::now())
        .unwrap();

    let router = build_router(state.clone());

    // Missing token -> 401 token_required
    let (st, _, b) = send_json(
        &router,
        Request::get("/api/memories").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(b["code"], "token_required");

    // Read token works on /api/memories/search
    let (st, _, b) = send_json(
        &router,
        Request::get("/api/memories/search?q=鉴权与搜索")
            .header("authorization", "Bearer tok_read")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["search_mode"], "fts5_trigram");
    assert_eq!(b["items"].as_array().unwrap().len(), 1);

    // Read token denied on /api/recordings -> 403
    let now_ms = Utc::now().timestamp_millis();
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("authorization", "Bearer tok_read")
            .header("recording-id", "0123456789abcdef01234567")
            .header("recorded-at-ms", now_ms.to_string())
            .body(Body::from(vec![0u8; 640]))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Recording token allowed on /api/recordings -> 204
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("authorization", "Bearer tok_rec")
            .header("recording-id", "0123456789abcdef01234567")
            .header("recorded-at-ms", now_ms.to_string())
            .body(Body::from(vec![0u8; 640]))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Plugin mutation without X-Memophin-Admin: 1 -> 403
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/plugins/capture_http/disable")
            .header("authorization", "Bearer tok_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(b["code"], "csrf_header_missing");

    // Non-owner token denied on /api/admin/plugins -> 403
    let (st, _, _) = send_json(
        &router,
        Request::get("/api/admin/plugins")
            .header("authorization", "Bearer tok_read")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner disables capture_http with X-Memophin-Admin: 1 -> 200, then /api/recordings returns 503
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/plugins/capture_http/disable")
            .header("authorization", "Bearer tok_owner")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["plugin"]["enabled"], false);
    assert_eq!(b["plugins"]["components"].as_object().unwrap().len(), BUILTIN_PLUGIN_IDS.len());

    let (st, hdr, b) = send_json(
        &router,
        Request::get("/api/recordings/status")
            .header("authorization", "Bearer tok_rec")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(b["code"], "recording_disabled");
    assert_eq!(hdr["x-memobaton-error"], "recording_disabled");

    // Owner toggles low_power on (must include X-Memophin-Admin: 1 when require_token is true)
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/core/low_power")
            .header("authorization", "Bearer tok_owner")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "low_power": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(b["code"], "csrf_header_missing");

    let (st, _, b) = send_json(
        &router,
        Request::post("/api/core/low_power")
            .header("authorization", "Bearer tok_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "low_power": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["low_power"], true);
    assert!(!b["paused_tasks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "proactive-insights"));
    assert_eq!(
        b["paused_tasks"].as_array().unwrap().iter().any(|v| v == "memory-organize"),
        state.is_llm_configured()
    );

    // Enable insights explicitly since it is now default_enabled=false (deferred).
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/plugins/insights/enable")
            .header("authorization", "Bearer tok_owner")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["plugin"]["enabled"], true);

    // Safe default: empty body, {}, and missing dry_run ALL default to dry_run=true (preview only)
    for (label, body) in [
        ("empty", Body::empty()),
        ("empty_json", Body::from("{}")),
        ("missing_key", Body::from(json!({ "other": 1 }).to_string())),
    ] {
        let (st, _, b) = send_json(
            &router,
            Request::post("/api/admin/plugins/insights/uninstall")
                .header("authorization", "Bearer tok_owner")
                .header("x-memophin-admin", "1")
                .header("content-type", "application/json")
                .body(body)
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "case {label}");
        assert_eq!(b["dry_run"], true, "case {label} must default to dry_run=true");
        assert_eq!(b["plugin"]["enabled"], true, "case {label} must keep insights enabled");
        assert!(state.plugins.is_enabled("insights"), "case {label}");
    }

    // Uninstall dry_run via JSON body leaves insights enabled with zero side effect
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/plugins/insights/uninstall")
            .header("authorization", "Bearer tok_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "dry_run": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["dry_run"], true);
    assert_eq!(b["plugin"]["enabled"], true);
    assert_eq!(b["restart_required"], false);
    assert_eq!(b["stop_failed"], false);
    assert!(state.plugins.is_enabled("insights"));

    // Defense-in-depth: query-param dry_run=1 is rejected with 400 and never uninstalls
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/plugins/insights/uninstall?dry_run=1")
            .header("authorization", "Bearer tok_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "invalid_input");
    assert!(state.plugins.is_enabled("insights"));

    // Update check_only via JSON body returns check_only: true and honest unimplemented status
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/plugins/insights/update")
            .header("authorization", "Bearer tok_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "check_only": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["check_only"], true);
    assert_eq!(b["available"], false);
    assert_eq!(b["updated"], false);
    assert_eq!(b["check_implemented"], false);
    let msg = b["message"].as_str().unwrap_or("");
    assert!(msg.contains("未实现在线版本检查"), "unexpected message: {msg}");
    assert!(!msg.contains("已是最新"), "misleading message: {msg}");
    assert!(state.plugins.is_enabled("insights"));

    // Explicit {"dry_run": false} executes real uninstall while preserving memories/audio
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/plugins/insights/uninstall")
            .header("authorization", "Bearer tok_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "dry_run": false }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["dry_run"], false);
    assert_eq!(b["plugin"]["enabled"], false);
    assert!(!state.plugins.is_enabled("insights"));
    assert_eq!(state.store.counts().unwrap().memories, 1);

    // Query-param check_only=1 is also rejected
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/plugins/insights/update?check_only=1")
            .header("authorization", "Bearer tok_owner")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "invalid_input");

    let (st, _, settings) = send_json(
        &router,
        Request::get("/api/admin/settings")
            .header("authorization", "Bearer tok_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(settings["host"].is_object());
    assert!(settings["plugins"].is_object());
    assert!(settings["access"].is_object());

    // Simulate restart recovery: capture_http stays disabled, low_power stays true, audio intact
    state.plugins.stop_all_workers();
    drop(router);
    drop(state);

    let restarted = AppState::new(&cfg).unwrap();
    assert!(!restarted.plugins.is_enabled("capture_http"));
    assert!(restarted.plugins.is_low_power());
    assert_eq!(restarted.store.counts().unwrap().audio, 1);
    assert_eq!(restarted.store.counts().unwrap().memories, 1);
    restarted.plugins.stop_all_workers();

    let _ = std::fs::remove_dir_all(&dir);
}

struct LazyMockAsr {
    loaded: std::sync::atomic::AtomicBool,
    should_fail: std::sync::atomic::AtomicBool,
    text: String,
}

impl LazyMockAsr {
    fn new(text: &str) -> Self {
        Self {
            loaded: std::sync::atomic::AtomicBool::new(false),
            should_fail: std::sync::atomic::AtomicBool::new(false),
            text: text.to_string(),
        }
    }
}

impl memobaton_core::asr::AsrProvider for LazyMockAsr {
    fn id(&self) -> &'static str {
        "asr.local_sherpa"
    }
    fn is_available(&self) -> bool {
        true
    }
    fn asset_bytes(&self) -> u64 {
        12_345
    }
    fn is_loaded(&self) -> bool {
        self.loaded.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn load(&self) -> Result<(), memobaton_core::asr::AsrError> {
        self.loaded.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    fn unload(&self) {
        self.loaded.store(false, std::sync::atomic::Ordering::SeqCst);
    }
    fn transcribe(
        &self,
        req: &memobaton_core::asr::AsrRequest,
        _cancel: &memobaton_core::asr::AsrCancelToken,
    ) -> Result<Vec<memobaton_core::asr::AsrUtterance>, memobaton_core::asr::AsrError> {
        if !self.is_loaded() {
            self.load()?;
        }
        if self.should_fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(memobaton_core::asr::AsrError {
                code: memobaton_core::asr::AsrErrorCode::InternalError,
                message: "simulated decode error".to_string(),
            });
        }
        let duration_ms = ((req.pcm.len() as u64) * 1000) / 32_000;
        Ok(vec![memobaton_core::asr::AsrUtterance {
            start_ms: 0,
            end_ms: duration_ms,
            text: self.text.clone(),
            language: Some("zh".to_string()),
        }])
    }
}

#[tokio::test]
async fn transcription_worker_pipeline_search_failure_and_restart() {
    let dir = temp_dir("asr_worker");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18792,
        require_token: false,
        read_only_db: false,
        ..Default::default()
    };

    let mock = std::sync::Arc::new(LazyMockAsr::new("测试原生队列转写与全文检索闭环"));
    let state = AppState::new_with_asr(&cfg, mock.clone()).unwrap();
    let router = build_router(state.clone());

    // Installing a provider alone must not start speech recognition.
    assert_eq!(state.plugins.report().components["transcription"].running_workers, 0);
    state.plugins.enable("transcription").unwrap();
    assert!(state.plugins.is_enabled("voiceprint"));
    // Recognition is enabled, but the model is still loaded lazily.
    let rep = state.plugins.report();
    assert!(rep.components["transcription"].installed);
    assert!(!rep.components["transcription"].loaded);
    assert_eq!(rep.components["transcription"].running_workers, 1);

    // A voiced recording with trailing silence is recognized immediately without tail carry-over hold.
    let now_ms = Utc::now().timestamp_millis();
    let mut pcm = [0u8, 16, 0, 240].repeat(8000);
    pcm.extend(vec![0u8; 32_000]); // 1s trailing silence ends the utterance naturally.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("recording-id", "aaaaaaaaaaaaaaaaaaaaaaaa")
            .header("recorded-at-ms", now_ms.to_string())
            .body(Body::from(pcm.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Wait up to 3s for queue to drain.
    let mut drained = false;
    for _ in 0..60 {
        let c = state.store.counts().unwrap();
        if c.audio_transcription_queue == 0 && c.segments == 1 {
            drained = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(drained, "queue did not drain: {:?}", state.store.counts());
    assert!(state.plugins.report().components["transcription"].loaded);

    // ASR is usable before the voice model. Never silently label the whole recording.
    let speaker_failures = state.store.failed_transcriptions().unwrap();
    assert_eq!(speaker_failures.len(), 1);
    assert_eq!(speaker_failures[0]["stage"], "speaker");
    state.plugins.model_changed("voiceprint");
    assert!(state.store.next_pending_transcription().unwrap().is_none());

    // GET /api/segments returns the segment with has_audio=true.
    let (st, _, segs) = send_json(
        &router,
        Request::get("/api/segments").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(segs["items"].as_array().unwrap().len(), 1);
    assert_eq!(segs["items"][0]["has_audio"], true);
    assert_eq!(segs["items"][0]["text"], "测试原生队列转写与全文检索闭环");

    // GET /api/memories and /api/memories/search return the segment as a MemoryItem ("s:<id>").
    let (st, _, mems) = send_json(
        &router,
        Request::get("/api/memories").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mems["items"][0]["kind"], "segment");
    assert!(mems["items"][0]["id"].as_str().unwrap().starts_with("s:"));
    assert_eq!(mems["items"][0]["has_audio"], true);

    let (st, _, search) = send_json(
        &router,
        Request::get("/api/memories/search?q=全文检索")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(search["search_mode"], "fts5_trigram");
    assert_eq!(search["items"].as_array().unwrap().len(), 1);
    assert_eq!(search["items"][0]["kind"], "segment");

    // Disable transcription -> worker stops and model unloads (loaded: false).
    let (st, _, dis) = send_json(
        &router,
        Request::post("/api/admin/plugins/transcription/disable")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dis["plugin"]["loaded"], false);
    assert_eq!(dis["plugin"]["running_workers"], 0);

    // Queue a recording while disabled -> stays queued across restart.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("recording-id", "bbbbbbbbbbbbbbbbbbbbbbbb")
            .header("recorded-at-ms", (now_ms + 1000).to_string())
            .body(Body::from(pcm.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    assert_eq!(state.store.counts().unwrap().audio_transcription_queue, 1);

    // Error handling: enable with failing provider -> records transcription_failures, keeps audio & queue row.
    mock.should_fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/plugins/transcription/enable")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mut failed = false;
    for _ in 0..60 {
        let c = state.store.counts().unwrap();
        if c.transcription_failures == 2 {
            failed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(failed, "expected speaker and ASR failures, got {:?}", state.store.counts());
    assert_eq!(state.store.counts().unwrap().audio, 2);
    assert_eq!(state.store.counts().unwrap().audio_transcription_queue, 1);

    // Retry a specific queued failure through the product API. No global reset.
    state.plugins.stop_all_workers();
    let (status, _, failures) = send_json(&router, Request::get("/api/admin/transcription/failures")
        .body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    let items = failures["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.contains(&speaker_failures[0]));
    let id = items.iter().find(|item| item["stage"] == "asr_internalerror")
        .expect("the second upload failed during ASR")["audio_id"].as_i64().unwrap();
    let path = format!("/api/admin/transcription/{id}/retry");
    let (status, _, _) = send_json(&router, Request::post(&path).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for expected in [true, false] {
        let (status, _, result) = send_json(&router, Request::post(&path)
            .header("x-memophin-admin", "1").body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result["queued"], expected);
    }
    drop(router);
    drop(state);
    let mock2 = std::sync::Arc::new(LazyMockAsr::new("重启后恢复转写成功"));
    let state2 = AppState::new_with_asr(&cfg, mock2).unwrap();
    let mut recovered = false;
    for _ in 0..60 {
        let c = state2.store.counts().unwrap();
        if c.audio_transcription_queue == 0 && c.segments == 2 {
            recovered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(recovered, "restart recovery failed: {:?}", state2.store.counts());
    let remaining = state2.store.failed_transcriptions().unwrap();
    assert!(remaining.contains(&speaker_failures[0]));
    assert!(remaining.iter().all(|item| item["stage"] == "speaker"));
    assert_eq!(remaining.len(), 2);
    state2.plugins.stop_all_workers();

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn round3_token_crud_llm_consent_organize_ask_mcp_and_skill() {
    let dir = temp_dir("round3");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18793,
        require_token: false,
        read_only_db: false,
        web_dir: None,
        mobile_dir: None,
        advertised_urls: vec!["http://192.168.1.10:18793".to_string()],
        external_access: true,
        organize_settle_secs: 15,
        llm_env_override: None,
    };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());

    for path in ["/api/status", "/api/core/runtime", "/api/core/status"] {
        let (st, _, b) = send_json(&router, Request::get(path).body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK, "path {path}");
        assert!(!b["instance_id"].as_str().unwrap_or("").is_empty(), "{path} instance_id");
        assert_eq!(b["require_token"], false, "{path}");
        assert_eq!(b["external_access"], true, "{path}");
        assert_eq!(b["advertised_urls"], json!(["http://192.168.1.10:18793"]), "{path}");
        assert_eq!(b["model_configured"]["ask"], false, "{path}");
        assert_eq!(b["model_configured"]["organize"], false, "{path}");
        assert_eq!(b["model_configured"]["summary"], false, "{path}");
    }

    // Cannot enable require_token before an active owner token exists
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/access/require_token")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "require_token": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "owner_token_required");

    // Token CRUD: create owner, read-only memory, dual memory+transcript, and recorder token
    let (st, _, owner_res) = send_json(
        &router,
        Request::post("/api/admin/tokens")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "name": "admin-main", "scopes": ["owner"], "client": "desktop-console" })
                    .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let owner_tok = owner_res["token"].as_str().unwrap().to_string();
    assert!(owner_tok.starts_with("lk_") && owner_tok.len() == 67);

    // Enable require_token dynamically -> takes effect immediately
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/access/require_token")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "require_token": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["require_token"], true);

    // Recording without token -> 401
    let now_ms = Utc::now().timestamp_millis();
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("recording-id", "111111111111111111111111")
            .header("recorded-at-ms", now_ms.to_string())
            .body(Body::from(vec![0u8; 640]))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Pair recorder -> 200 and allows recording upload
    let (st, _, rec_res) = send_json(
        &router,
        Request::post("/api/admin/recorders/pair")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "phone-pair-1" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rec_tok = rec_res["token"].as_str().unwrap().to_string();
    assert_eq!(rec_res["scopes"], json!(["transcript:write"]));

    let (st, _, _) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("authorization", format!("Bearer {rec_tok}"))
            .header("recording-id", "111111111111111111111111")
            .header("recorded-at-ms", now_ms.to_string())
            .body(Body::from(vec![0u8; 640]))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Create scoped tokens for MCP/Skill checks (4-category model)
    let (_, _, mem_res) = send_json(
        &router,
        Request::post("/api/admin/tokens")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "name": "mem-only", "scopes": ["activity:read"] }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    let mem_tok = mem_res["token"].as_str().unwrap().to_string();

    let (_, _, conv_res) = send_json(
        &router,
        Request::post("/api/admin/tokens")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "name": "mem-and-tr", "scopes": ["activity:read", "transcript:read"] })
                    .to_string(),
            ))
            .unwrap(),
    )
    .await;
    let conv_tok = conv_res["token"].as_str().unwrap().to_string();

    // Token list must NEVER expose hashes or secrets
    let (st, _, tok_list) = send_json(
        &router,
        Request::get("/api/admin/tokens")
            .header("authorization", format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let list_str = tok_list.to_string();
    assert!(!list_str.contains(&owner_tok));
    assert!(!list_str.contains("\"hash\""));
    assert!(!list_str.contains("\"secret\""));

    // LLM cloud consent gate: non-loopback without consent -> 400 consent_required
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/llm")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "openai",
                    "base_url": "https://api.openai.com/v1",
                    "model": "gpt-4o-mini",
                    "consent": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "consent_required");

    // Non-owner tokens cannot invoke /api/admin/ask (403); owner gets 400 llm_not_configured.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/ask")
            .header("authorization", format!("Bearer {mem_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "question": "今天说了什么" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/ask")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "question": "今天说了什么" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "llm_not_configured");

    // Manual runs must not race the default background worker.
    memobaton_core::guided::save_guided_settings(
        &state.store,
        &memobaton_core::guided::GuidedSettings { auto_organize: false, ..Default::default() },
    ).unwrap();
    // Configure loopback LLM (no consent needed) and mock provider for organize & ask
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/llm")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "ollama",
                    "base_url": "http://127.0.0.1:11434",
                    "model": "qwen2.5"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["configured"], true);

    // Add segments across two sources -> organize via mock LLM strictly per source
    let now = Utc::now();
    state
        .store
        .insert_segment("src-alpha", "device", now, now, Some("zh"), "阿尔法项目发布日期定在下周五")
        .unwrap();
    state
        .store
        .insert_segment("src-beta", "device", now, now, Some("zh"), "贝塔团队讨论了数据库备份策略")
        .unwrap();

    state.organizer.set_provider_override(Some(std::sync::Arc::new(
        memobaton_core::llm::MockLlmProvider::with_fn("mock-qwen", |msgs| {
            let content = &msgs[1].content;
            if content.contains("阿尔法") && content.contains("贝塔") {
                Ok("```json\n[{\"lines\":[1],\"title\":\"阿尔法发布\",\"text\":\"阿尔法项目发布日期定在下周五\",\"kind\":\"summary\"},{\"lines\":[2],\"title\":\"备份策略\",\"text\":\"贝塔团队讨论了数据库备份策略\",\"kind\":\"summary\"}]\n```".to_string())
            } else if content.contains("阿尔法") {
                Ok("```json\n[{\"title\":\"阿尔法发布\",\"text\":\"阿尔法项目发布日期定在下周五\",\"kind\":\"summary\"}]\n```".to_string())
            } else {
                Ok("[{\"title\":\"备份策略\",\"text\":\"贝塔团队讨论了数据库备份策略\",\"kind\":\"summary\"}]".to_string())
            }
        }),
    )));

    let (st, _, org_status) = send_json(
        &router,
        Request::get("/api/admin/organize")
            .header("authorization", format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(org_status["pending"], 2);
    assert_eq!(org_status["enabled"], false, "manual organization must work without automatic processing");

    let (st, _, org_run) = send_json(
        &router,
        Request::post("/api/admin/organize")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(org_run["created_memories"], 2);
    assert_eq!(org_run["pending"], 0);

    // FTS5 search finds organized memory
    let (st, _, sres) = send_json(
        &router,
        Request::get("/api/memories/search?q=发布日期")
            .header("authorization", format!("Bearer {mem_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sres["search_mode"], "fts5_trigram");
    assert!(!sres["items"].as_array().unwrap().is_empty());

    // Non-owner token cannot call /api/admin/ask (403); owner gets 200 with answer + sources.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/ask")
            .header("authorization", format!("Bearer {mem_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "question": "发布日期" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, ask_res) = send_json(
        &router,
        Request::post("/api/admin/ask")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "question": "发布日期" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ask_res["used_llm"], true);
    assert!(!ask_res["sources"].as_array().unwrap().is_empty());

    // Disable LLM endpoint
    let (st, _, dis_llm) = send_json(
        &router,
        Request::post("/api/admin/llm/disable")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dis_llm["configured"], false);

    // MCP HTTP: initialize, notifications/initialized (202), ping, tools/list, tools/call(recall)
    let (st, hdrs, init_res) = send_json(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {mem_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } })
                    .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(hdrs.contains_key("mcp-session-id"));
    assert_eq!(init_res["result"]["serverInfo"]["name"], "memobaton");

    let (st, _, _) = send_json(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {mem_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::ACCEPTED);

    let (st, _, list_res) = send_json(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {mem_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let mem_tools: Vec<&str> = list_res["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(mem_tools.contains(&"recall"));
    assert!(!mem_tools.contains(&"get_conversation"));
    assert!(!mem_tools.contains(&"get_transcripts"));
    assert!(!mem_tools.contains(&"search_transcript"));
    assert!(!mem_tools.contains(&"report"));

    let (st, _, call_res) = send_json(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {mem_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": { "name": "recall", "arguments": { "query": "发布日期" } }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(call_res["result"]["isError"], false);
    assert!(!call_res["result"]["structuredContent"]["items"]
        .as_array()
        .unwrap()
        .is_empty());

    // Skill HTTP API: tools, recall, unauthorized tool -> 403, missing token -> 401
    let (st, hdrs, b) = send_json(
        &router,
        Request::get("/api/skill/tools").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    assert_eq!(hdrs["www-authenticate"], "Bearer");
    assert_eq!(b["code"], "token_required");

    let (st, _, stools) = send_json(
        &router,
        Request::get("/api/skill/tools")
            .header("authorization", format!("Bearer {conv_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(stools["api_base"], "/api/skill");
    assert!(stools["allowed_tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "get_conversation"));

    let (st, _, s_recall) = send_json(
        &router,
        Request::post("/api/skill/tools/recall")
            .header("authorization", format!("Bearer {mem_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "query": "发布日期" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!s_recall["items"].as_array().unwrap().is_empty());

    let (st, _, s_deny) = send_json(
        &router,
        Request::post("/api/skill/tools/report")
            .header("authorization", format!("Bearer {mem_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "text": "denied write" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(s_deny["code"], "permission_denied");

    // /api/skill/call alias
    let (st, _, s_alias) = send_json(
        &router,
        Request::post("/api/skill/call")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "tool": "create_todo", "arguments": { "title": "提交代码评审" } })
                    .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s_alias["ok"], true);

    // Disable mcp_http & skill_api -> 404
    for plugin in ["mcp_http", "skill_api"] {
        let (st, _, _) = send_json(
            &router,
            Request::post(format!("/api/admin/plugins/{plugin}/disable"))
                .header("authorization", format!("Bearer {owner_tok}"))
                .header("x-memophin-admin", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    let (st, _, _) = send_json(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "jsonrpc": "2.0", "id": 9, "method": "ping" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _, _) = send_json(
        &router,
        Request::get("/api/skill/tools")
            .header("authorization", format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // Revoke mem_tok -> returns 401
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/tokens/revoke")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "mem-only" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = send_json(
        &router,
        Request::get("/api/memories")
            .header("authorization", format!("Bearer {mem_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn cli_pair_local_token_cmds_and_fail_closed_guard() {
    let bin = env!("CARGO_BIN_EXE_memobaton-server");
    let dir = temp_dir("cli_guard");

    // 1. Fail-closed: 0.0.0.0 without --require-token -> non-zero exit
    let out = std::process::Command::new(bin)
        .args(["--data-dir", dir.to_str().unwrap(), "--host", "0.0.0.0", "--port", "19999"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Refusing to bind non-loopback host without --require-token"),
        "unexpected stderr: {stderr}"
    );

    // 2. Fail-closed: 0.0.0.0 with --require-token but zero owner tokens -> non-zero exit
    let out = std::process::Command::new(bin)
        .args([
            "--data-dir",
            dir.to_str().unwrap(),
            "--host",
            "0.0.0.0",
            "--port",
            "19999",
            "--require-token",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Refusing to bind non-loopback host without an active owner token"),
        "unexpected stderr: {stderr}"
    );

    // 3. pair-local --json creates instance_id + lk_<64-hex> tokens
    let out = std::process::Command::new(bin)
        .args(["--data-dir", dir.to_str().unwrap(), "pair-local", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let pair1: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(pair1["ready"], true);
    let inst = pair1["instance_id"].as_str().unwrap();
    let con_tok = pair1["console_token"].as_str().unwrap();
    let rec_tok = pair1["recording_token"].as_str().unwrap();
    assert!(!inst.is_empty());
    assert!(con_tok.starts_with("lk_") && con_tok.len() == 67);
    assert!(rec_tok.starts_with("lk_") && rec_tok.len() == 67);

    // 4. pair-local --json reuses valid existing env tokens
    let out2 = std::process::Command::new(bin)
        .args(["--data-dir", dir.to_str().unwrap(), "pair-local", "--json"])
        .env("MEMOPHIN_EXISTING_CONSOLE_TOKEN", con_tok)
        .env("MEMOPHIN_EXISTING_RECORDING_TOKEN", rec_tok)
        .output()
        .unwrap();
    assert!(out2.status.success());
    let pair2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(pair2["instance_id"], inst);
    assert_eq!(pair2["console_token"], con_tok);
    assert_eq!(pair2["recording_token"], rec_tok);

    // 5. token create / list / revoke --json
    let tc = std::process::Command::new(bin)
        .args([
            "--data-dir",
            dir.to_str().unwrap(),
            "token",
            "create",
            "--name",
            "cli-agent",
            "--scopes",
            "memory:read,commitments:read",
            "--client",
            "cli-test",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(tc.status.success());
    let tc_j: Value = serde_json::from_slice(&tc.stdout).unwrap();
    assert_eq!(tc_j["name"], "cli-agent");
    assert!(tc_j["token"].as_str().unwrap().starts_with("lk_"));
    assert_eq!(tc_j["scopes"], json!(["memory:read", "commitments:read"]));

    let tl = std::process::Command::new(bin)
        .args(["--data-dir", dir.to_str().unwrap(), "token", "list", "--json"])
        .output()
        .unwrap();
    assert!(tl.status.success());
    let tl_j: Value = serde_json::from_slice(&tl.stdout).unwrap();
    assert!(tl_j["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "cli-agent"));

    let tr = std::process::Command::new(bin)
        .args([
            "--data-dir",
            dir.to_str().unwrap(),
            "token",
            "revoke",
            "--name",
            "cli-agent",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(tr.status.success());
    let tr_j: Value = serde_json::from_slice(&tr.stdout).unwrap();
    assert_eq!(tr_j["ok"], true);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn p0_1_unified_category_and_source_permissions() {
    let dir = temp_dir("p0_1_perms");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18794,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());

    let now = Utc::now();
    // Seed two distinct sources with unique markers in BOTH memories and segments.
    let alpha_mem_id = state
        .store
        .insert_memory(
            "source-alpha",
            "device",
            "summary",
            "ALPHA_SECRET_MEM 阿尔法项目核心记忆",
            Some("阿尔法记忆标题"),
            now,
        )
        .unwrap();
    let beta_mem_id = state
        .store
        .insert_memory(
            "source-beta",
            "device",
            "summary",
            "BETA_SECRET_MEM 贝塔项目核心记忆",
            Some("贝塔记忆标题"),
            now,
        )
        .unwrap();
    state
        .store
        .insert_segment(
            "source-alpha",
            "device",
            now,
            now,
            Some("zh"),
            "ALPHA_SECRET_SEG 阿尔法项目转写片段",
        )
        .unwrap();
    state
        .store
        .insert_segment(
            "source-beta",
            "device",
            now,
            now,
            Some("zh"),
            "BETA_SECRET_SEG 贝塔项目转写片段",
        )
        .unwrap();

    // Seed an audio/receipt row for source-beta to verify counts masking.
    state
        .store
        .commit_recording(
            "source-beta",
            "0123456789abcdef01234567",
            "deadbeef",
            "beta.wav",
            now,
            &vec![0; 32_000],
        )
        .unwrap();

    // Create owner token first, then create scoped tokens via POST /api/admin/tokens.
    let owner_tok = "tok_owner_p01";
    state
        .store
        .insert_token("owner-p01", owner_tok, &["owner"], "console")
        .unwrap();

    let create_tok = |name: &'static str, scopes: Vec<&'static str>, sources: Option<Vec<&'static str>>| {
        let router = router.clone();
        async move {
            let mut body = json!({ "name": name, "scopes": scopes });
            if let Some(s) = sources {
                body["sources"] = json!(s);
            }
            let (st, _, res) = send_json(
                &router,
                Request::post("/api/admin/tokens")
                    .header("authorization", format!("Bearer {owner_tok}"))
                    .header("x-memophin-admin", "1")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await;
            assert_eq!(st, StatusCode::OK, "create token {name}: {res}");
            res["token"].as_str().unwrap().to_string()
        }
    };

    let sys_tok = create_tok("sys-only", vec!["system:read"], None).await;
    let tr_tok = create_tok("tr-only", vec!["transcript:read"], None).await;
    let mem_tok = create_tok("mem-only", vec!["activity:read"], None).await;
    let alpha_tok = create_tok(
        "alpha-mem",
        vec!["activity:read", "transcript:read"],
        Some(vec!["source-alpha"]),
    )
    .await;
    let empty_src_tok = create_tok("empty-src", vec!["activity:read"], Some(vec![])).await;
    let rev_tok = create_tok("revoked-tok", vec!["activity:read"], None).await;

    // Revoke rev_tok.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/tokens/revoke")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "revoked-tok" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // GET /api/admin/tokens includes allowed_sources field.
    let (st, _, tok_list) = send_json(
        &router,
        Request::get("/api/admin/tokens")
            .header("authorization", format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let alpha_rec = tok_list["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "alpha-mem")
        .unwrap();
    assert_eq!(alpha_rec["allowed_sources"], json!(["source-alpha"]));
    let empty_rec = tok_list["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "empty-src")
        .unwrap();
    assert_eq!(empty_rec["allowed_sources"], json!([]));

    // Capture prompts passed to Ask LLM.
    let captured_prompts = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let cap_ref = std::sync::Arc::clone(&captured_prompts);
    state.organizer.set_provider_override(Some(std::sync::Arc::new(
        memobaton_core::llm::MockLlmProvider::with_fn("mock-ask", move |msgs| {
            let joined = msgs
                .iter()
                .map(|m| m.content.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            cap_ref.lock().unwrap().push(joined);
            Ok("mock answer".to_string())
        }),
    )));

    // 1. Anonymous & revoked -> 401 when require_token=true.
    for path in ["/api/memories", "/api/memories/search?q=ALPHA", "/api/segments", "/api/status"] {
        let (st, _, _) = send_json(&router, Request::get(path).body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "anon {path}");
        let (st, _, _) = send_json(
            &router,
            Request::get(path)
                .header("authorization", format!("Bearer {rev_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED, "revoked {path}");
    }

    // 2. system:read-only -> 403 on all data/ask/recall endpoints, ZERO counts leaked in status endpoints.
    for path in [
        "/api/memories",
        "/api/memories/search?q=ALPHA",
        "/api/segments",
    ] {
        let (st, _, b) = send_json(
            &router,
            Request::get(path)
                .header("authorization", format!("Bearer {sys_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "sys-only {path}");
        assert_eq!(b["code"], "permission_denied");
    }
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/ask")
            .header("authorization", format!("Bearer {sys_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "question": "ALPHA" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(b["code"], "permission_denied");
    assert!(captured_prompts.lock().unwrap().is_empty());

    let (st, _, b) = send_json(
        &router,
        Request::post("/api/skill/tools/recall")
            .header("authorization", format!("Bearer {sys_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "query": "ALPHA" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(b["code"], "permission_denied");

    for status_path in ["/api/status", "/api/core/runtime", "/api/core/status"] {
        let (st, _, b) = send_json(
            &router,
            Request::get(status_path)
                .header("authorization", format!("Bearer {sys_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{status_path}");
        let counts = if status_path == "/api/core/status" {
            &b["status"]["counts"]
        } else {
            &b["counts"]
        };
        assert_eq!(counts["memories"], 0, "{status_path}");
        assert_eq!(counts["segments"], 0, "{status_path}");
        assert_eq!(counts["audio"], 0, "{status_path}");
        assert_eq!(counts["recording_receipts"], 0, "{status_path}");
        assert_eq!(counts["audio_transcription_queue"], 0, "{status_path}");
        assert_eq!(counts["transcription_failures"], 0, "{status_path}");
        assert_eq!(counts["sources"], 0, "{status_path}");
        assert_eq!(counts["tokens"], 0, "{status_path}");
    }

    // 3. transcript:read-only -> only s:*, ZERO m:*, 403 on kind=summary, Ask LLM sees ZERO memory text.
    for path in ["/api/memories", "/api/memories/search?q=SECRET"] {
        let (st, _, b) = send_json(
            &router,
            Request::get(path)
                .header("authorization", format!("Bearer {tr_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "tr {path}");
        let items = b["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "tr {path}: {b}");
        assert!(items.iter().all(|it| it["id"].as_str().unwrap().starts_with("s:")));
    }
    let (st, _, b) = send_json(
        &router,
        Request::get("/api/memories?kind=summary")
            .header("authorization", format!("Bearer {tr_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(b["code"], "permission_denied");

    // MCP recall with transcript:read-only returns ONLY s:*
    let (st, _, mcp_tr) = send_json(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {tr_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": { "name": "recall", "arguments": { "query": "SECRET" } }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let tr_items = mcp_tr["result"]["structuredContent"]["items"].as_array().unwrap();
    assert_eq!(tr_items.len(), 2);
    assert!(tr_items.iter().all(|it| it["id"].as_str().unwrap().starts_with("s:")));

    // transcript:read-only must NOT have get_conversation.
    let (st, _, tr_conv) = send_json(
        &router,
        Request::post("/api/skill/tools/get_conversation")
            .header("authorization", format!("Bearer {tr_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "id": format!("m:{alpha_mem_id}") }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(tr_conv["code"], "permission_denied");

    // Ask with non-owner transcript:read-only -> 403 (owner-only outbound LLM guard).
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/ask")
            .header("authorization", format!("Bearer {tr_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "question": "SECRET" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let _ = &captured_prompts;

    // Organized memory grants do not imply raw transcript or audio access.
    for path in ["/api/memories", "/api/memories/search?q=SECRET", "/api/memories/search?q=SECRET&hybrid=false"] {
        let (st, _, b) = send_json(&router, Request::get(path)
            .header("authorization",format!("Bearer {mem_tok}")).body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(b["items"].as_array().unwrap().len(), 2);
        assert!(!b.to_string().contains("SECRET_SEG"));
    }
    for path in ["/api/segments", "/api/recordings/1/audio", "/api/memories/search?kind=segment&q=SECRET"] {
        let (st, _, _) = send_json(&router, Request::get(path)
            .header("authorization",format!("Bearer {mem_tok}")).body(Body::empty()).unwrap()).await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }
    let (st, _, b) = send_json(&router, Request::post("/mcp")
        .header("authorization",format!("Bearer {mem_tok}"))
        .header("content-type","application/json")
        .body(Body::from(json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"recall","arguments":{"query":"SECRET"}}}).to_string())).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    assert!(b.to_string().contains("SECRET_MEM"));
    assert!(!b.to_string().contains("SECRET_SEG"));

    // 5. source-restricted token (source-alpha only) -> ZERO source-beta anywhere.
    for path in ["/api/memories", "/api/memories/search?q=SECRET", "/api/memories?source=source-beta"] {
        let (st, _, b) = send_json(
            &router,
            Request::get(path)
                .header("authorization", format!("Bearer {alpha_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "alpha {path}");
        let raw = b.to_string();
        assert!(!raw.contains("source-beta"), "leak in {path}: {raw}");
        assert!(!raw.contains("BETA_SECRET"), "leak in {path}: {raw}");
    }
    let (st, _, b) = send_json(
        &router,
        Request::get("/api/segments")
            .header("authorization", format!("Bearer {alpha_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["items"].as_array().unwrap().len(), 1);
    assert_eq!(b["items"][0]["source"], "source-alpha");

    // Counts masked strictly to source-alpha (source-beta audio/receipt/mem/seg excluded).
    let (st, _, alpha_status) = send_json(
        &router,
        Request::get("/api/status")
            .header("authorization", format!("Bearer {alpha_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(alpha_status["counts"]["sources"], 1);
    assert_eq!(alpha_status["counts"]["memories"], 1);
    assert_eq!(alpha_status["counts"]["segments"], 1);
    assert_eq!(alpha_status["counts"]["audio"], 0);
    assert_eq!(alpha_status["counts"]["recording_receipts"], 0);
    assert_eq!(alpha_status["counts"]["tokens"], 0);

    // Skill get_conversation on source-beta memory -> 404 not_found (no existence leak).
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/skill/tools/get_conversation")
            .header("authorization", format!("Bearer {alpha_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "id": format!("m:{beta_mem_id}") }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(b["code"], "not_found");

    // Skill get_conversation on source-alpha memory -> 200.
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/skill/tools/get_conversation")
            .header("authorization", format!("Bearer {alpha_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "id": format!("m:{alpha_mem_id}") }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["memory"]["source"], "source-alpha");

    // MCP recall & Skill recall with source-restricted token -> ZERO source-beta.
    let (st, _, s_recall) = send_json(
        &router,
        Request::post("/api/skill/tools/recall")
            .header("authorization", format!("Bearer {alpha_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "query": "SECRET" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!s_recall.to_string().contains("BETA_SECRET"));
    assert_eq!(s_recall["items"].as_array().unwrap().len(), 2);

    // Non-owner source-restricted token cannot invoke /api/admin/ask (owner-only outbound LLM guard).
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/ask")
            .header("authorization", format!("Bearer {alpha_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "question": "SECRET" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Empty allowed_sources: [] -> DeniedEmpty (sees 0 items and 0 counts).
    let (st, _, empty_mems) = send_json(
        &router,
        Request::get("/api/memories")
            .header("authorization", format!("Bearer {empty_src_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(empty_mems["items"].as_array().unwrap().len(), 0);
    let (st, _, empty_st) = send_json(
        &router,
        Request::get("/api/status")
            .header("authorization", format!("Bearer {empty_src_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(empty_st["counts"]["memories"], 0);
    assert_eq!(empty_st["counts"]["segments"], 0);

    // Owner sees full counts and all sources.
    let (st, _, owner_st) = send_json(
        &router,
        Request::get("/api/status")
            .header("authorization", format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(owner_st["counts"]["memories"], 2);
    assert_eq!(owner_st["counts"]["segments"], 2);
    assert_eq!(owner_st["counts"]["audio"], 1);
    assert_eq!(owner_st["counts"]["sources"], 2);

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn p0_3_unified_sqlite_pagination() {
    let dir = temp_dir("p0_3_page");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18795,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());

    let owner_tok = "tok_owner_p03";
    state
        .store
        .insert_token("owner-p03", owner_tok, &["owner"], "console")
        .unwrap();
    let alpha_tok = "tok_alpha_p03";
    state
        .store
        .create_token_with_sources(
            "alpha-p03",
            alpha_tok,
            &["memory:read", "memory:cross_source"],
            "agent",
            "test",
            "",
            Some(vec!["src-alpha".to_string()]),
        )
        .unwrap();

    // Insert 125 identical-kind memories with distinct timestamps.
    let base = Utc::now() - Duration::hours(5);
    for i in 0..125 {
        let src = if i % 2 == 0 { "src-alpha" } else { "src-beta" };
        let ts = base + Duration::seconds(i);
        state
            .store
            .insert_memory(
                src,
                "device",
                "summary",
                &format!("PAGINATION_TOKEN 第 {i:03} 条测试记忆"),
                Some(&format!("标题 {i:03}")),
                ts,
            )
            .unwrap();
    }

    // Walk offsets 0,20,40,60,80,100,120 on BOTH /api/memories and /api/memories/search.
    for (label, base_path) in [
        ("list", "/api/memories"),
        ("search", "/api/memories/search?q=PAGINATION_TOKEN"),
    ] {
        let mut seen = std::collections::HashSet::new();
        for (page_idx, offset) in [0usize, 20, 40, 60, 80, 100, 120].iter().enumerate() {
            let sep = if base_path.contains('?') { '&' } else { '?' };
            let url = format!("{base_path}{sep}limit=20&offset={offset}");
            let (st, _, b) = send_json(
                &router,
                Request::get(&url)
                    .header("authorization", format!("Bearer {owner_tok}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(st, StatusCode::OK, "{label} offset={offset}");
            let items = b["items"].as_array().unwrap();
            let expected_len = if page_idx < 6 { 20 } else { 5 };
            let expected_more = page_idx < 6;
            assert_eq!(items.len(), expected_len, "{label} offset={offset}");
            assert_eq!(b["has_more"], expected_more, "{label} offset={offset}");
            assert_eq!(b["offset"], *offset, "{label} offset={offset}");
            if expected_more {
                assert_eq!(b["next_offset"], *offset + 20, "{label} offset={offset}");
            } else {
                assert!(b["next_offset"].is_null(), "{label} offset={offset}");
            }
            for it in items {
                let id = it["id"].as_str().unwrap().to_string();
                assert!(seen.insert(id.clone()), "{label} duplicate id {id}");
            }
        }
        assert_eq!(seen.len(), 125, "{label} must return all 125 unique IDs");
    }

    // Source filtering BEFORE pagination: alpha_tok sees 63 src-alpha items (even indices 0..=124).
    let mut alpha_seen = std::collections::HashSet::new();
    let mut offset = 0usize;
    loop {
        let url = format!("/api/memories?limit=20&offset={offset}");
        let (st, _, b) = send_json(
            &router,
            Request::get(&url)
                .header("authorization", format!("Bearer {alpha_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let items = b["items"].as_array().unwrap();
        for it in items {
            assert_eq!(it["source"], "src-alpha");
            assert!(alpha_seen.insert(it["id"].as_str().unwrap().to_string()));
        }
        if b["has_more"].as_bool().unwrap() {
            offset = b["next_offset"].as_u64().unwrap() as usize;
        } else {
            break;
        }
    }
    assert_eq!(alpha_seen.len(), 63);

    // Mixed memories + segments with IDENTICAL timestamps -> stable deterministic order, zero drops/dups.
    let same_ts = Utc::now();
    for i in 0..15 {
        state
            .store
            .insert_memory(
                "src-same",
                "device",
                "summary",
                &format!("SAMETS_ITEM 记忆 {i}"),
                None,
                same_ts,
            )
            .unwrap();
        state
            .store
            .insert_segment(
                "src-same",
                "device",
                same_ts,
                same_ts,
                Some("zh"),
                &format!("SAMETS_ITEM 转写 {i}"),
            )
            .unwrap();
    }
    let mut mixed_ids_pass1 = Vec::new();
    let mut off = 0usize;
    loop {
        let url = format!("/api/memories/search?q=SAMETS_ITEM&limit=7&offset={off}");
        let (st, _, b) = send_json(
            &router,
            Request::get(&url)
                .header("authorization", format!("Bearer {owner_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        for it in b["items"].as_array().unwrap() {
            mixed_ids_pass1.push(it["id"].as_str().unwrap().to_string());
        }
        if b["has_more"].as_bool().unwrap() {
            off = b["next_offset"].as_u64().unwrap() as usize;
        } else {
            break;
        }
    }
    assert_eq!(mixed_ids_pass1.len(), 30);
    let mixed_unique: std::collections::HashSet<_> = mixed_ids_pass1.iter().cloned().collect();
    assert_eq!(mixed_unique.len(), 30);
    // First 15 are memories (kind_rank 0 < 1), next 15 are segments (kind_rank 1).
    assert!(mixed_ids_pass1[..15].iter().all(|id| id.starts_with("m:")));
    assert!(mixed_ids_pass1[15..].iter().all(|id| id.starts_with("s:")));

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn r6_llm_api_key_reuse_strictly_scoped_to_provider_and_endpoint() {
    use axum::Router;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;

    async fn spawn_auth_capturing_mock() -> (String, Arc<Mutex<Vec<Option<String>>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_ref = Arc::clone(&seen);
        let app = Router::new().route(
            "/v1/chat/completions",
            axum::routing::post(move |headers: axum::http::HeaderMap| {
                let s = Arc::clone(&seen_ref);
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .map(ToString::to_string);
                    s.lock().unwrap().push(auth);
                    axum::Json(json!({
                        "model": "mock-model",
                        "choices": [{ "message": { "role": "assistant", "content": "OK" } }]
                    }))
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://127.0.0.1:{}/v1", addr.port()), seen)
    }

    let (mock_a_url, seen_a) = spawn_auth_capturing_mock().await;
    let (mock_b_url, seen_b) = spawn_auth_capturing_mock().await;

    let dir = temp_dir("r6_llm_key_reuse");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18794,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());

    let owner_tok = "tok_owner_r6_llm";
    state
        .store
        .insert_token("owner-r6-llm", owner_tok, &["owner"], "console")
        .unwrap();

    // 1. Save initial config pointing to mock_a with secret key.
    let (st, _, body) = send_json(
        &router,
        Request::post("/api/admin/llm")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "openai",
                    "base_url": mock_a_url,
                    "model": "m-a",
                    "api_key": "sk-secret-a",
                    "consent": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["has_api_key"], true);

    // 2. Test same provider + canonical URL (with trailing slash) and empty api_key -> MUST reuse key.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/llm/test")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "OpenAI",
                    "base_url": format!("{mock_a_url}/"),
                    "model": "m-a"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(seen_a.lock().unwrap().last().cloned().flatten().as_deref(), Some("Bearer sk-secret-a"));

    // 3. Test DIFFERENT base_url (mock_b) with empty api_key -> MUST NOT send old Authorization header!
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/llm/test")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "openai",
                    "base_url": mock_b_url,
                    "model": "m-b"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(seen_b.lock().unwrap().last().cloned().flatten(), None);

    // 4. Test override specifying ONLY base_url (omitting provider) -> MUST still NOT leak key to mock_b!
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/llm/test")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "base_url": mock_b_url,
                    "model": "m-b"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(seen_b.lock().unwrap().last().cloned().flatten(), None);

    // 5. Test non-loopback URL without consent -> 400 consent_required.
    let (st, _, err_body) = send_json(
        &router,
        Request::post("/api/admin/llm/test")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "openai",
                    "base_url": "https://api.example.com/v1",
                    "model": "m-cloud",
                    "consent": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(err_body["code"], "consent_required");

    // 6. Save same provider + canonical URL with empty api_key -> retains key.
    let (st, _, body) = send_json(
        &router,
        Request::post("/api/admin/llm")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "openai",
                    "base_url": format!("{mock_a_url}/"),
                    "model": "m-a-2"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["has_api_key"], true);

    // 7. Save different provider (same base_url) with empty api_key -> MUST drop key.
    let (st, _, body) = send_json(
        &router,
        Request::post("/api/admin/llm")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "deepseek",
                    "base_url": mock_a_url,
                    "model": "m-ds"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["has_api_key"], false);

    // 8. Re-save secret on mock_a, then save different base_url (mock_b) with empty api_key -> MUST drop key.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/llm")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "openai",
                    "base_url": mock_a_url,
                    "model": "m-a",
                    "api_key": "sk-secret-a"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, body) = send_json(
        &router,
        Request::post("/api/admin/llm")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "openai",
                    "base_url": mock_b_url,
                    "model": "m-b"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["has_api_key"], false);

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn wave2_unified_apis_safety_and_sync() {
    let dir = temp_dir("wave2");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18790,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    state
        .store
        .insert_token("owner", "tok_w2_owner", &["owner"], "console")
        .unwrap();
    state
        .store
        .insert_token("rec", "tok_w2_rec", &["transcript:write"], "recorder")
        .unwrap();
    let agent_id = state
        .store
        .insert_token(
            "agent-a",
            "tok_w2_a",
            &["memory:read", "memory:write", "commitments:read", "commitments:write", "project:Alpha"],
            "cli",
        )
        .unwrap();
    let router = build_router(state.clone());

    // 1. Listening pause enforces 503 recording_paused on POST /api/recordings.
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/listening/pause")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "paused": true, "reason": "meeting" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["paused"], true);

    let (st, _, b) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("authorization", "Bearer tok_w2_rec")
            .header("recording-id", "w2-paused-0001")
            .header("recorded-at-ms", Utc::now().timestamp_millis().to_string())
            .body(Body::from(vec![0u8; 3200]))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(b["code"], "recording_paused");

    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/listening/pause")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "paused": false }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // A source mute is reversible and independent of the hub-wide pause.
    let sources = "/api/admin/listening/sources";
    let change = |token: &str, paused: bool| Request::post(sources)
        .header("authorization", format!("Bearer {token}"))
        .header("x-memobaton-admin", "1")
        .header("content-type", "application/json")
        .body(Body::from(json!({"name":"rec","paused":paused}).to_string())).unwrap();
    assert_eq!(send_json(&router, change("tok_w2_rec", true)).await.0, StatusCode::FORBIDDEN);
    for muted in [true, false] {
        assert_eq!(send_json(&router, change("tok_w2_owner", muted)).await.0, StatusCode::OK);
        let (_, _, list) = send_json(&router, Request::get(sources)
            .header("authorization", "Bearer tok_w2_owner").body(Body::empty()).unwrap()).await;
        let rec = list["items"].as_array().unwrap().iter().find(|s| s["name"] == "rec").unwrap();
        assert_eq!(rec["paused"], muted);
        for (token, expected) in [("tok_w2_rec", muted), ("tok_w2_owner", false)] {
            let (st, _, _) = send_json(&router, Request::get("/api/recordings/status")
                .header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap()).await;
            assert_eq!(st, if expected { StatusCode::SERVICE_UNAVAILABLE } else { StatusCode::OK });
        }
        if muted {
            let (_, _, body) = send_json(&router, Request::post("/api/recordings")
                .header("authorization", "Bearer tok_w2_rec").header("x-device-id", "other")
                .body(Body::empty()).unwrap()).await;
            assert_eq!(body["code"], "recording_paused");
        }
    }

    // 2. Device revocation rejects upload with 403 device_revoked.
    let (st, _, dev) = send_json(
        &router,
        Request::post("/api/admin/devices")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "id": "dev-1", "name": "Phone", "kind": "android", "source_name": "rec" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dev["id"], "dev-1");
    let (st, _, _) = send_json(
        &router,
        Request::delete("/api/admin/devices/dev-1")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/recordings")
            .header("authorization", "Bearer tok_w2_rec")
            .header("recording-id", "w2-revoked-0001")
            .header("recorded-at-ms", Utc::now().timestamp_millis().to_string())
            .body(Body::from(vec![0u8; 3200]))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(b["code"], "device_revoked");

    // 3. Soft delete & restore memory hides it from search and restores cleanly.
    let mid = state
        .store
        .insert_memory("s1", "system", "summary", "独特软删除测试标记词", Some("软删"), Utc::now())
        .unwrap();
    let (st, _, b) = send_json(
        &router,
        Request::delete(format!("/api/memories/m:{mid}"))
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["deleted"], true);
    let (st, _, b) = send_json(
        &router,
        Request::get("/api/memories/search?q=软删除测试&hybrid=true")
            .header("authorization", "Bearer tok_w2_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(b["items"].as_array().unwrap().is_empty());
    assert_eq!(b["search_mode"], "fts5_trigram");

    let (st, _, _) = send_json(
        &router,
        Request::post(format!("/api/memories/m:{mid}/restore"))
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, b) = send_json(
        &router,
        Request::get("/api/memories/search?q=软删除测试")
            .header("authorization", "Bearer tok_w2_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["items"].as_array().unwrap().len(), 1);

    // 4. Plugin config routes semantic api_key to isolated secret store (never SQLite) and rejects arbitrary secret keys; plan_components enforces remote consent gate.
    let (st, _, b) = send_json(
        &router,
        Request::put("/api/admin/plugins/semantic/config")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "secret_token": "sk-no" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(b["code"], "invalid_input");

    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/plugins/plan")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "capability_id": "embedding.provider",
                    "power_preference": "low_power",
                    "allow_remote_fallback": true,
                    "cloud_consent": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(b["selection"]["selected"].is_null());

    for (method, path, body) in [
        ("POST", "/api/admin/rules/check", json!({"configured":{}})),
        ("PUT", "/api/admin/rules", json!({"expected_version":0,"restore_package":"builtin"})),
    ] {
        let (status, _, _) = send_json(
            &router,
            Request::builder().method(method).uri(path)
                .header("authorization", "Bearer tok_w2_rec")
                .header("x-memobaton-admin", "1")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string())).unwrap(),
        ).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    // 5. Rules optimistic concurrency & backup path traversal rejection.
    let (st, _, b) = send_json(
        &router,
        Request::get("/api/admin/rules")
            .header("authorization", "Bearer tok_w2_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ver = b["rules"]["version"].as_u64().unwrap();
    let (st, _, b) = send_json(
        &router,
        Request::put("/api/admin/rules")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "expected_version": ver,
                    "patch": { "project_organize": "优先保留用户最新原话" },
                    "reason": "test"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(b["version"].as_u64().unwrap(), ver + 1);
    let (st, _, _) = send_json(
        &router,
        Request::put("/api/admin/rules")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "expected_version": ver, "patch": { "project_organize": "stale" } }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    let (st, _, bk) = send_json(
        &router,
        Request::post("/api/admin/backups/create")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(bk["secrets_included"], false);
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/backups/verify")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "filename": "../memophin.sqlite3" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    // 6. Connections config never embeds tokens; token rotate preserves scopes & invalidates old secret.
    let (st, _, cfg_tpl) = send_json(
        &router,
        Request::post("/api/admin/connections/config")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "client": "codex" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!cfg_tpl.to_string().contains("tok_w2_"));

    let (st, _, rot) = send_json(
        &router,
        Request::post(format!("/api/admin/tokens/{agent_id}/rotate"))
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let new_tok = rot["new_token"].as_str().unwrap().to_string();
    assert_eq!(rot["token"]["scopes"], json!(["memory:read", "memory:write", "commitments:read", "commitments:write", "project:Alpha"]));
    let (st, _, _) = send_json(
        &router,
        Request::get("/api/projects")
            .header("authorization", "Bearer tok_w2_a")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (st, _, _) = send_json(
        &router,
        Request::get("/api/projects")
            .header("authorization", format!("Bearer {new_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // 7. Health & audit endpoints return populated records.
    let (st, _, health) = send_json(
        &router,
        Request::get("/api/admin/health")
            .header("authorization", "Bearer tok_w2_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(health["checks"]["db_integrity_ok"], true);
    let (st, _, audit) = send_json(
        &router,
        Request::get("/api/admin/audit?limit=50")
            .header("authorization", "Bearer tok_w2_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!audit["items"].as_array().unwrap().is_empty());

    // 8. Projects HTTP create/resolve/turns & Todos shared state.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/projects")
            .header("authorization", "Bearer tok_w2_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "id": "Alpha",
                    "display_name": "Alpha Project",
                    "repo": "git@github.com:org/alpha.git",
                    "workspace_path": "/Users/me/code/alpha"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, resolved) = send_json(
        &router,
        Request::post("/api/projects/resolve")
            .header("authorization", format!("Bearer {new_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "repo": "https://github.com/org/alpha" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(resolved["status"], "matched");
    assert_eq!(resolved["project"]["id"], "Alpha");

    let (st, _, detail) = send_json(
        &router,
        Request::get("/api/projects/Alpha")
            .header("authorization", format!("Bearer {new_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["handoff_mode"], "raw_only");
    assert_eq!(detail["unorganized_turns"], 0);

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn wave3_p0_p1_p2_regression_suite() {
    let dir = temp_dir("wave3_reg");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18791,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    state
        .store
        .insert_token("owner", "tok_w3_owner", &["owner"], "console")
        .unwrap();
    state
        .store
        .insert_token(
            "reader-ab",
            "tok_w3_read",
            &["memory:read", "project:Alpha", "project:Beta"],
            "cli",
        )
        .unwrap();
    state
        .store
        .insert_token("sys-only", "tok_w3_sys", &["system:read"], "cli")
        .unwrap();
    let restricted_id = state
        .store
        .create_token_with_sources(
            "restricted-ab",
            "tok_w3_restr",
            &["memory:read", "memory:write", "project:Alpha", "project:Beta"],
            "cli",
            "test",
            "",
            Some(vec!["agent:99".to_string()]),
        )
        .unwrap();
    state
        .store
        .insert_token(
            "write-only-a",
            "tok_w3_wo",
            &["memory:write", "project:Alpha"],
            "cli",
        )
        .unwrap();
    let router = build_router(state.clone());

    // Owner creates Alpha & Beta projects.
    for pid in ["Alpha", "Beta"] {
        let (st, _, _) = send_json(
            &router,
            Request::post("/api/projects")
                .header("authorization", "Bearer tok_w3_owner")
                .header("x-memophin-admin", "1")
                .header("content-type", "application/json")
                .body(Body::from(json!({ "id": pid, "display_name": pid }).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // P0-1: Read-only token cannot mutate/bind/merge projects; system:read cannot list/resolve.
    let (st, _, _) = send_json(
        &router,
        Request::patch("/api/projects/Alpha")
            .header("authorization", "Bearer tok_w3_read")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "manual_notes": "evil" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/projects/Alpha/bindings")
            .header("authorization", "Bearer tok_w3_read")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "kind": "alias", "value": "evil" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/projects/merge")
            .header("authorization", "Bearer tok_w3_read")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "source_project_id": "Alpha", "target_project_id": "Beta" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send_json(
        &router,
        Request::get("/api/projects")
            .header("authorization", "Bearer tok_w3_sys")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/projects/resolve")
            .header("authorization", "Bearer tok_w3_sys")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "Alpha" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Under the 4-category model, `tok_w3_restr` has `project:write` (no per-project/source lock),
    // so merging projects is permitted. Verify `read-only` and `system:read` remain denied above.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/projects/merge")
            .header("authorization", "Bearer tok_w3_restr")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "source_project_id": "Alpha", "target_project_id": "Beta" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    // Undo the merge so subsequent assertions run against Alpha and Beta separately.
    let (st, _, merges_body) = send_json(
        &router,
        Request::get("/api/projects/merges")
            .header("authorization", "Bearer tok_w3_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    if st == StatusCode::OK {
        if let Some(mid) = merges_body["items"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|m| m["merge_id"].as_i64())
        {
            let _ = send_json(
                &router,
                Request::post(&format!("/api/projects/merges/{mid}/undo"))
                    .header("authorization", "Bearer tok_w3_owner")
                    .header("x-memophin-admin", "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        }
    }

    // P0-3: Source-restricted and write-only tokens cannot trigger project organize.
    for bad_tok in ["tok_w3_restr", "tok_w3_wo"] {
        let (st, _, _) = send_json(
            &router,
            Request::post("/api/projects/Alpha/organize")
                .header("authorization", format!("Bearer {bad_tok}"))
                .header("content-type", "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    // P0-4a: D6 report with omitted turn.source defaults to "original" (write-only receipt omits turn echo).
    let (st, _, rep) = send_json(
        &router,
        Request::post("/api/context/report")
            .header("authorization", "Bearer tok_w3_wo")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "project_id": "Alpha",
                    "turn": { "user": "省略 source 字段测试" }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rep}");
    assert!(rep["material_id"].is_string());

    // P0-4b: GET /api/projects/{id}/turns emits `items` alongside `turns`, with defaulted source="original".
    let (st, _, turns_resp) = send_json(
        &router,
        Request::get("/api/projects/Alpha/turns")
            .header("authorization", "Bearer tok_w3_read")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(turns_resp["items"].as_array().unwrap().len(), 1);
    assert_eq!(turns_resp["items"], turns_resp["turns"]);
    assert_eq!(turns_resp["items"][0]["turn"]["source"], "original");

    // P0-4c: PATCH /api/admin/tokens/{id} clears allowed_sources when passed explicit null.
    let (st, _, patched) = send_json(
        &router,
        Request::patch(format!("/api/admin/tokens/{restricted_id}"))
            .header("authorization", "Bearer tok_w3_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "allowed_sources": null }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(patched["token"]["allowed_sources"].is_null());

    // P1-1: Semantic is ON by default; explicitly disabling it must persist and keep engine disabled
    // even when config is updated, storing api_key in .secrets (not SQLite), and reindex returns 409.
    state.plugins.disable("semantic").unwrap();
    let (st, _, sem_cfg) = send_json(
        &router,
        Request::put("/api/admin/plugins/semantic/config")
            .header("authorization", "Bearer tok_w3_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "enabled": true,
                    "provider": "openai_compat",
                    "base_url": "http://127.0.0.1:11434/v1",
                    "model": "nomic-embed-text",
                    "api_key": "sk-embed-isolated"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{sem_cfg}");
    assert!(!state.semantic.is_enabled(), "must not enable engine while plugin is disabled");
    let raw_kv = state.store.get_kv("semantic.config.v1").unwrap().unwrap();
    assert!(!raw_kv.contains("sk-embed-isolated"));
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/semantic/reindex")
            .header("authorization", "Bearer tok_w3_owner")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(b["code"], "plugin_disabled");

    // P1-3: GET /api/memories supports date, since, until, and cursor filters.
    let old_dt = chrono::DateTime::parse_from_rfc3339("2025-01-10T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let new_dt = chrono::DateTime::parse_from_rfc3339("2026-06-15T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    state.store.insert_memory("s1", "system", "summary", "old mem", None, old_dt).unwrap();
    state.store.insert_memory("s1", "system", "summary", "new mem", None, new_dt).unwrap();
    let (st, _, filtered) = send_json(
        &router,
        Request::get("/api/memories?date=2026-06-15")
            .header("authorization", "Bearer tok_w3_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["items"][0]["text"], "new mem");

    // P1-4: Rules mcp_guidance propagates into get_my_permissions.global_instructions.
    let (st, _, rules_resp) = send_json(
        &router,
        Request::get("/api/admin/rules")
            .header("authorization", "Bearer tok_w3_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let rver = rules_resp["rules"]["version"].as_u64().unwrap();
    let (st, _, _) = send_json(
        &router,
        Request::put("/api/admin/rules")
            .header("authorization", "Bearer tok_w3_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "expected_version": rver,
                    "patch": { "mcp_guidance": { "zh": "来自规则中心的指引", "en": "Rule guidance EN" } }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, perms) = send_json(
        &router,
        Request::get("/api/skill/permissions?lang=en")
            .header("authorization", "Bearer tok_w3_read")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(perms["global_instructions"]
        .as_str()
        .unwrap()
        .contains("Rule guidance EN"));

    for (token, confirm, expected) in [
        ("tok_w3_read", true, StatusCode::FORBIDDEN),
        ("tok_w3_owner", false, StatusCode::BAD_REQUEST),
        ("tok_w3_owner", true, StatusCode::FAILED_DEPENDENCY),
    ] {
        let (status, _, _) = send_json(
            &router,
            Request::post("/api/admin/voiceprint/history")
                .header("authorization", format!("Bearer {token}"))
                .header("x-memobaton-admin", "1")
                .header("content-type", "application/json")
                .body(Body::from(json!({"confirm":confirm}).to_string()))
                .unwrap(),
        ).await;
        assert_eq!(status, expected);
    }

    // P1-5: Voiceprint & plugins response fields match SDK contract.
    let (st, _, vp) = send_json(
        &router,
        Request::get("/api/admin/voiceprint")
            .header("authorization", "Bearer tok_w3_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(vp["installed"], false);
    assert_eq!(vp["provider"], "speaker.sherpa_ffi");
    assert_eq!(vp["pending_count"], 0);
    let (st, _, pl) = send_json(
        &router,
        Request::get("/api/admin/plugins")
            .header("authorization", "Bearer tok_w3_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(pl["components"]["capture_http"]["selected"].is_boolean());
    assert!(pl["components"]["capture_http"]["state"].is_string());

    // P2: OAuth clients list returns 404 when OAuth is inactive (mcp_http disabled).
    state.plugins.disable("mcp_http").unwrap();
    let (st, _, _) = send_json(
        &router,
        Request::get("/api/admin/oauth/clients")
            .header("authorization", "Bearer tok_w3_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);

    // P2: Cannot revoke the last active owner token when require_token=true.
    let (st, _, rev) = send_json(
        &router,
        Request::post("/api/admin/tokens/revoke")
            .header("authorization", "Bearer tok_w3_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "owner" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(rev["code"], "last_owner_token");

    // P2: GET /api/recordings/status returns 403 device_revoked for removed device.
    let _ = send_json(
        &router,
        Request::post("/api/admin/devices")
            .header("authorization", "Bearer tok_w3_owner")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "id": "dev-r", "name": "Removed", "kind": "android", "source_name": "dev-r" }).to_string()))
            .unwrap(),
    )
    .await;
    let _ = send_json(
        &router,
        Request::delete("/api/admin/devices/dev-r")
            .header("authorization", "Bearer tok_w3_owner")
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let (st, _, b) = send_json(
        &router,
        Request::get("/api/recordings/status")
            .header("authorization", "Bearer tok_w3_owner")
            .header("x-device-id", "dev-r")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(b["code"], "device_revoked");

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn review_fix_session_routes_and_unorganized_turns_http() {
    let dir = temp_dir("review_fix_http");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18792,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    state
        .store
        .insert_token("owner", "tok_rf_owner", &["owner"], "console")
        .unwrap();
    state
        .store
        .insert_token(
            "a1",
            "tok_rf_a1",
            &["memory:read", "memory:write", "commitments:read", "commitments:write", "project:RP"],
            "a1",
        )
        .unwrap();
    let router = build_router(state.clone());

    let (st, _, _) = send_json(
        &router,
        Request::post("/api/context/report")
            .header("authorization", "Bearer tok_rf_a1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "project_id": "RP",
                    "session_id": "S-one",
                    "message_id": "m1",
                    "turn": { "user": "HTTP_S1_TURN", "reply": "r1" }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/context/report")
            .header("authorization", "Bearer tok_rf_a1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "project_id": "RP",
                    "session_id": "S-two",
                    "message_id": "m2",
                    "turn": { "user": "HTTP_S2_TURN", "reply": "r2" }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // P2: Without summary row, unorganized_turns == 2.
    let (st, _, detail) = send_json(
        &router,
        Request::get("/api/projects/RP")
            .header("authorization", "Bearer tok_rf_a1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(detail["summary_status"], "not_organized");
    assert_eq!(detail["unorganized_turns"], 2);
    assert_eq!(detail["scope_context"]["mode"], "project");
    assert_eq!(detail["sessions"].as_array().unwrap().len(), 2);

    // P1-02: Session-scoped GET /api/projects/RP?session_id=S-two isolates turns & separates project_shared.
    let (st, _, s_detail) = send_json(
        &router,
        Request::get("/api/projects/RP?session_id=S-two")
            .header("authorization", "Bearer tok_rf_a1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(s_detail["scope_context"]["mode"], "session");
    assert_eq!(s_detail["scope_context"]["session_id"], "S-two");
    assert_eq!(s_detail["recent_turns"].as_array().unwrap().len(), 1);
    assert_eq!(s_detail["recent_turns"][0]["turn"]["user"], "HTTP_S2_TURN");
    assert_eq!(s_detail["project_shared"]["scope"], "project");
    assert_eq!(s_detail["project_shared"]["unorganized_turns"], 2);

    // P1-02: GET /api/projects/RP/sessions lists both sessions.
    let (st, _, sessions) = send_json(
        &router,
        Request::get("/api/projects/RP/sessions")
            .header("authorization", "Bearer tok_rf_a1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(sessions["items"].as_array().unwrap().len(), 2);

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn wave2_activity_pure_turn_handoff_and_patch_todo_title_due() {
    let dir = temp_dir("wave2_polish");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18799,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());

    state
        .store
        .insert_token("owner", "tok_w2_owner", &["owner"], "console")
        .unwrap();
    state
        .store
        .insert_token(
            "agent-w2",
            "tok_w2_agent",
            &[
                "project:W2P",
                "memory:read",
                "memory:write",
                "commitments:read",
                "commitments:write",
            ],
            "test-client",
        )
        .unwrap();

    // 1. Pure-turn report (no facts/items) -> get_handoff MUST update last_context_returned.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/context/report")
            .header("authorization", "Bearer tok_w2_agent")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "project_id": "W2P",
                    "session_id": "s-pure",
                    "message_id": "pure-1",
                    "turn": { "source": "original", "user": "pure turn question", "reply": "pure reply" }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, handoff_res) = send_json(
        &router,
        Request::post("/api/context/get_handoff")
            .header("authorization", "Bearer tok_w2_agent")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "project_id": "W2P" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(handoff_res["recent_turns"].as_array().unwrap().len(), 1);

    let (st, _, act) = send_json(
        &router,
        Request::get("/api/admin/agents/activity")
            .header("authorization", "Bearer tok_w2_owner")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let agent_row = act["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "agent-w2")
        .unwrap();
    assert!(
        agent_row["observed"]["last_context_returned"].is_string(),
        "expected last_context_returned after pure-turn get_handoff, got {agent_row}"
    );

    // 2. PATCH /api/todos/{id} edits title/due/clears due with null/enforces version conflict.
    let (st, _, created) = send_json(
        &router,
        Request::post("/api/todos")
            .header("authorization", "Bearer tok_w2_agent")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "project_id": "W2P",
                    "title": "initial todo",
                    "due": "2026-12-30"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let tid = created["todo"]["id"].as_str().unwrap().to_string();

    let (st, _, patched) = send_json(
        &router,
        Request::patch(format!("/api/todos/{tid}"))
            .header("authorization", "Bearer tok_w2_agent")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "project_id": "W2P",
                    "version": 1,
                    "title": "updated todo",
                    "due": "2027-01-20"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "patch failed: {patched}");
    assert_eq!(patched["todo"]["title"], "updated todo");
    assert_eq!(patched["todo"]["due"], "2027-01-20");
    assert_eq!(patched["todo"]["status"], "open");
    assert_eq!(patched["todo"]["version"], 2);

    // Clear due with explicit JSON null.
    let (st, _, cleared) = send_json(
        &router,
        Request::patch(format!("/api/todos/{tid}"))
            .header("authorization", "Bearer tok_w2_agent")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "project_id": "W2P",
                    "version": 2,
                    "due": null
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(cleared["todo"]["due"].is_null());
    assert_eq!(cleared["todo"]["version"], 3);

    // Stale version rejected with 409 Conflict.
    let (st, _, _) = send_json(
        &router,
        Request::patch(format!("/api/todos/{tid}"))
            .header("authorization", "Bearer tok_w2_agent")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "project_id": "W2P",
                    "version": 1,
                    "title": "stale write"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn pairing_http_lifecycle_empty_db_privilege_guards_and_concurrent_claims() {
    let dir = temp_dir("pair-http");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18799,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());

    // Bootstrap owner + recording token (DB otherwise completely empty: no projects/memories).
    let owner_tok = "tok_pair_owner";
    state
        .store
        .insert_token("pair-owner", owner_tok, &["owner"], "console")
        .unwrap();
    let rec_tok = "tok_pair_rec";
    state
        .store
        .insert_token("pair-rec", rec_tok, &["transcript:write"], "recorder")
        .unwrap();

    // Existing recording credential CANNOT create pairing links or escalate to admin.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/pairing-links")
            .header("authorization", format!("Bearer {rec_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "purpose": "device_record" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // CSRF header required on write.
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/admin/pairing-links")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "purpose": "mobile_client" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(b["code"], "csrf_header_missing");

    // Cannot mint owner or admin via pairing link.
    for bad_scope in ["owner", "admin"] {
        let (st, _, _) = send_json(
            &router,
            Request::post("/api/admin/pairing-links")
                .header("authorization", format!("Bearer {owner_tok}"))
                .header("x-memophin-admin", "1")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "purpose": "device_record",
                        "scopes": [bad_scope]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN);
    }

    // Issue link on empty DB.
    let (st, hdrs, created) = send_json(
        &router,
        Request::post("/api/admin/pairing-links")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("host", "127.0.0.1:18799")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "purpose": "mobile_client",
                    "name": "ios-test",
                    "display_name": "iPhone Test",
                    "ttl_secs": 300
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hdrs["cache-control"], "no-store");
    let link_id = created["id"].as_str().unwrap().to_string();
    let secret = created["secret"].as_str().unwrap().to_string();
    let url = created["url"].as_str().unwrap().to_string();
    assert!(url.contains(&format!("#pair={secret}")));

    // Admin list never leaks secret or hash.
    let (st, _, list) = send_json(
        &router,
        Request::get("/api/admin/pairing-links")
            .header("authorization", format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let list_str = serde_json::to_string(&list).unwrap();
    assert!(!list_str.contains(&secret));
    assert!(!list_str.contains("secret_hash"));
    assert_eq!(list["items"][0]["status"], "active");

    // Preview via header NEVER consumes link; query ?code= is rejected.
    let (st, p_hdrs, prev) = send_json(
        &router,
        Request::get("/api/pair/preview")
            .header("x-memophin-pair-secret", &secret)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(p_hdrs["cache-control"], "no-store");
    assert_eq!(prev["valid"], true);
    assert_eq!(prev["purpose"], "mobile_client");
    assert_eq!(prev["display_name"], "iPhone Test");

    let (st, _, q_prev) = send_json(
        &router,
        Request::get(format!("/api/pair/preview?code={secret}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(q_prev["valid"], false);

    // Wrong expected_purpose fails without consuming link.
    let (st, _, b) = send_json(
        &router,
        Request::post("/api/pair/claim")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "secret": secret, "expected_purpose": "desktop_recorder" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(b["code"], "pairing_purpose_mismatch");

    // Concurrent HTTP claims (mobile_client now requires expected_instance_id) -> strictly 1 succeeds!
    let inst_id = state.instance_id.clone();
    let mut futs = Vec::new();
    for i in 0..6 {
        let r = router.clone();
        let s = secret.clone();
        let inst = inst_id.clone();
        futs.push(tokio::spawn(async move {
            send_json(
                &r,
                Request::post("/api/pair/claim")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "secret": s,
                            "expected_purpose": "mobile_client",
                            "expected_instance_id": inst,
                            "device_name": format!("dev-{i}")
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
        }));
    }
    let mut ok = 0;
    let mut conflict = 0;
    let mut claimed_token = String::new();
    for fut in futs {
        let (st, chdrs, body) = fut.await.unwrap();
        assert_eq!(chdrs["cache-control"], "no-store");
        if st == StatusCode::OK {
            ok += 1;
            claimed_token = body["token"].as_str().unwrap().to_string();
        } else if st == StatusCode::CONFLICT {
            conflict += 1;
            assert_eq!(body["code"], "pairing_already_claimed");
        } else {
            panic!("unexpected status {st}: {body}");
        }
    }
    assert_eq!(ok, 1);
    assert_eq!(conflict, 5);
    assert!(claimed_token.starts_with("lk_"));

    // Claimed mobile_client token is now unified as full owner.
    let (st, _, _) = send_json(
        &router,
        Request::get("/api/admin/pairing-links")
            .header("authorization", format!("Bearer {claimed_token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Issue another link and cancel it via DELETE.
    let (st, _, l2) = send_json(
        &router,
        Request::post("/api/admin/pairing-links")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "purpose": "device_record" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let l2_id = l2["id"].as_str().unwrap();
    let l2_secret = l2["secret"].as_str().unwrap();

    let (st, _, _) = send_json(
        &router,
        Request::delete(format!("/api/admin/pairing-links/{l2_id}"))
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, _, b) = send_json(
        &router,
        Request::post("/api/pair/claim")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "secret": l2_secret }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::GONE);
    assert_eq!(b["code"], "pairing_cancelled");

    // Ensure pairing link audit log never leaked secrets.
    let _ = link_id;
    let logs = memobaton_core::ops::list_audit_log(&state.store, 50, 0).unwrap();
    let logs_json = serde_json::to_string(&logs).unwrap();
    assert!(!logs_json.contains(&secret));
    assert!(!logs_json.contains(l2_secret));
    assert!(!logs_json.contains(&claimed_token));

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn resources_http_ed25519_check_install_rollback_delete_and_plugin_update() {
    use memobaton_core::resources::{
        add_trusted_key, generate_ed25519_keypair, sha256_hex, sign_manifest, ResourceManifest,
    };

    let dir = temp_dir("res-http");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18798,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let owner_tok = "tok_res_owner";
    state
        .store
        .insert_token("res-owner", owner_tok, &["owner"], "console")
        .unwrap();
    let (pkcs8, pub_hex) = generate_ed25519_keypair().unwrap();
    add_trusted_key(&state.store, "pub-1", &pub_hex, "Release").unwrap();
    state
        .store
        .insert_memory("u1", "agent", "summary", "preserve me", None, Utc::now())
        .unwrap();
    let router = build_router(state.clone());

    let p1 = r#"{"model":"mini-embed","dims":4,"v":1}"#;
    let mut m1 = ResourceManifest {
        id: "mini-embed".into(),
        version: "1.0.0".into(),
        kind: "semantic".into(),
        engine: "semantic-local".into(),
        platform: "any".into(),
        arch: "any".into(),
        sha256: sha256_hex(p1.as_bytes()),
        size_bytes: p1.len() as u64,
        min_free_bytes: None,
        key_id: "pub-1".into(),
        signature: String::new(),
        model_signature: "local:mini-embed@1".into(),
        entry_file: "model.json".into(),
    };
    m1.signature = sign_manifest(&m1, &pkcs8).unwrap();

    // Check signed manifest via /api/admin/resources/check.
    let (st, _, chk) = send_json(
        &router,
        Request::post("/api/admin/resources/check")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "manifest": m1 }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(chk["accepted"], true);
    assert_eq!(chk["signature_verified"], true);

    // Plugin update check WITH manifest returns check_implemented: true.
    let (st, _, upd) = send_json(
        &router,
        Request::post("/api/admin/plugins/semantic/update")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "check_only": true, "manifest": m1 }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(upd["check_implemented"], true);
    assert_eq!(upd["available"], true);

    // Install v1 and v2, rollback to v1, delete v2, verify memory preserved.
    let (st, _, ins1) = send_json(
        &router,
        Request::post("/api/admin/resources/install")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "manifest": m1, "payload_text": p1 }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ins1["active_version"], "1.0.0");

    let p2 = r#"{"model":"mini-embed","dims":4,"v":2}"#;
    let mut m2 = m1.clone();
    m2.version = "2.0.0".into();
    m2.sha256 = sha256_hex(p2.as_bytes());
    m2.size_bytes = p2.len() as u64;
    m2.model_signature = "local:mini-embed@2".into();
    m2.signature = sign_manifest(&m2, &pkcs8).unwrap();

    // Corrupt payload rejected with 422; v1 stays active.
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/admin/resources/install")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "manifest": m2, "payload_text": "bad!" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);

    let (st, _, ins2) = send_json(
        &router,
        Request::post("/api/admin/resources/install")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "manifest": m2, "payload_text": p2 }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ins2["active_version"], "2.0.0");
    assert_eq!(ins2["previous_version"], "1.0.0");

    // Deleting active version returns 409 resource_in_use.
    let (st, _, b) = send_json(
        &router,
        Request::delete("/api/admin/resources/mini-embed/2.0.0")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(b["code"], "resource_in_use");

    // Rollback to 1.0.0.
    let (st, _, rb) = send_json(
        &router,
        Request::post("/api/admin/resources/mini-embed/rollback")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rb["active_version"], "1.0.0");

    // Delete inactive 2.0.0 succeeds and preserves user memories.
    let (st, _, del) = send_json(
        &router,
        Request::delete("/api/admin/resources/mini-embed/2.0.0")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(del["ok"], true);
    assert_eq!(state.store.counts().unwrap().memories, 1);

    let (st, _, listing) = send_json(
        &router,
        Request::get("/api/admin/resources")
            .header("authorization", format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(listing["packs"].as_array().unwrap().len(), 1);
    assert_eq!(listing["pointers"][0]["active_version"], "1.0.0");

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn static_web_serving_spa_fallback_and_path_traversal_blocking() {
    let dir = temp_dir("web-static");
    let web_dir = dir.join("web-dist");
    std::fs::create_dir_all(web_dir.join("assets")).unwrap();
    std::fs::write(web_dir.join("index.html"), "<!doctype html><div id='root'>Memophin</div>").unwrap();
    std::fs::write(web_dir.join("assets").join("app.js"), "console.log('ok');").unwrap();
    std::fs::write(web_dir.join("assets").join("app.css"), "body{margin:0}").unwrap();
    std::fs::write(dir.join("secret.txt"), "TOP-SECRET").unwrap();

    let cfg = ServerConfig {
        data_dir: dir.join("data"),
        host: "127.0.0.1".into(),
        port: 18797,
        require_token: true,
        read_only_db: false,
        web_dir: Some(web_dir),
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());

    // Root serves index.html with nosniff even when require_token=true (API remains protected).
    let resp = router
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
    assert!(resp.headers()["content-type"].to_str().unwrap().starts_with("text/html"));
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&body).contains("Memophin"));

    // Static assets served with correct MIME and immutable cache header.
    let js_resp = router
        .clone()
        .oneshot(Request::get("/assets/app.js").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(js_resp.status(), StatusCode::OK);
    assert_eq!(js_resp.headers()["x-content-type-options"], "nosniff");
    assert!(js_resp.headers()["content-type"].to_str().unwrap().contains("javascript"));
    assert!(js_resp.headers()["cache-control"].to_str().unwrap().contains("immutable"));

    // SPA client route falls back to index.html.
    let spa_resp = router
        .clone()
        .oneshot(Request::get("/devices/pairing").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(spa_resp.status(), StatusCode::OK);
    let spa_body = spa_resp.into_body().collect().await.unwrap().to_bytes();
    assert!(String::from_utf8_lossy(&spa_body).contains("Memophin"));

    // Missing /api/* returns JSON 404 (never index.html).
    let (st, _, api_404) = send_json(
        &router,
        Request::get("/api/does-not-exist").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert_eq!(api_404["code"], "not_found");

    // Missing asset file returns 404 (not index.html).
    let miss = router
        .clone()
        .oneshot(Request::get("/assets/missing.js").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(miss.status(), StatusCode::NOT_FOUND);

    // Path traversal blocked.
    for evil in ["/%2e%2e/secret.txt", "/assets/../../secret.txt", "/..%5csecret.txt"] {
        let r = router
            .clone()
            .oneshot(Request::get(evil).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_ne!(r.status(), StatusCode::OK, "traversal must fail for {evil}");
    }

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn p0_1_patch_remove_last_project_never_escalates_http() {
    let dir = temp_dir("p0_1_http_no_escalate");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18798,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());

    let owner_tok = "tok_owner_p01_esc";
    state
        .store
        .insert_token("owner-esc", owner_tok, &["owner"], "console")
        .unwrap();

    let b_tok = "tok_agent_b_p01_esc";
    let b_id = state
        .store
        .insert_token("agent-b", b_tok, &["memory:read", "memory:write"], "codex")
        .unwrap();
    let a_tok = "tok_agent_a_p01_esc";
    let a_id = state
        .store
        .create_token_with_sources(
            "agent-a",
            a_tok,
            &["project:P1", "memory:read"],
            "codex",
            "test",
            "agent-a",
            Some(vec![format!("agent:{b_id}")]),
        )
        .unwrap();

    // B writes a non-project turn + legacy memory/segment.
    let (st, _, mb) = send_json(
        &router,
        Request::post("/api/context/report")
            .header("authorization", format!("Bearer {b_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "session_id": "sb",
                    "message_id": "mb1",
                    "turn": { "source": "original", "user": "B_HTTP_SECRET", "reply": "ok" }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "report failed: {mb}");
    let mat_id = mb["material_id"].as_str().unwrap().to_string();
    let now = Utc::now();
    state
        .store
        .insert_memory(&format!("agent:{b_id}"), "agent", "summary", "B_MEM_SECRET", None, now)
        .unwrap();
    state
        .store
        .insert_segment(&format!("agent:{b_id}"), "agent", now, now, None, "B_SEG_SECRET")
        .unwrap();

    // Under the 4-category model, `a_tok` has `project:read` (all projects + non-project Agent sessions),
    // so it CAN read Agent B's non-project report, but MUST STILL be forbidden from personal voice memories/segments!
    let (st, _, ev) = send_json(
        &router,
        Request::post("/api/context/get_evidence")
            .header("authorization", format!("Bearer {a_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "material_id": mat_id }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "get_evidence: {ev}");
    for path in ["/api/memories", "/api/memories/search?q=SECRET"] {
        let (st, _, b) = send_json(
            &router,
            Request::get(path)
                .header("authorization", format!("Bearer {a_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "voice memories blocked for project:read {path}: {b}");
    }

    // PATCH with legacy `memory:read` is now rejected; update to `project:read` keeps voice isolation intact.
    let (st, _, patched) = send_json(
        &router,
        Request::patch(&format!("/api/admin/tokens/{a_id}"))
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "scopes": ["project:read"] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "patch failed: {patched}");
    for path in ["/api/memories", "/api/memories/search?q=SECRET", "/api/segments"] {
        let (st, _, b) = send_json(
            &router,
            Request::get(path)
                .header("authorization", format!("Bearer {a_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "after patch {path}: {b}");
    }
    let (st, _, _) = send_json(
        &router,
        Request::post("/api/context/get_evidence")
            .header("authorization", format!("Bearer {a_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "material_id": mat_id }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    for (tool, body_json) in [
        ("list_agent_conversations", json!({})),
        ("recall", json!({ "query": "SECRET" })),
        ("query_facts", json!({})),
        ("list_changes", json!({})),
    ] {
        let (st, _, body) = send_json(
            &router,
            Request::post(&format!("/api/context/{tool}"))
                .header("authorization", format!("Bearer {a_tok}"))
                .header("content-type", "application/json")
                .body(Body::from(body_json.to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "tool {tool}: {body}");
        assert!(!body.to_string().contains("B_MEM_SECRET"), "voice memory leak in {tool}");
        assert!(!body.to_string().contains("B_SEG_SECRET"), "voice segment leak in {tool}");
    }
    let (st, _, h) = send_json(
        &router,
        Request::post("/api/context/get_handoff")
            .header("authorization", format!("Bearer {a_tok}"))
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!h.to_string().contains("B_MEM_SECRET"));
    assert!(!h.to_string().contains("B_SEG_SECRET"));

    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn p0_2_and_p0_3_restore_revokes_tokens_backfills_wav_and_respects_delete_tombstone() {
    let root = temp_dir("p0_2_3_http");
    let src_dir = root.join("src");
    let backup_dir = root.join("backups");
    let dst_dir = root.join("restored");

    let cfg1 = ServerConfig {
        data_dir: src_dir.clone(),
        host: "127.0.0.1".into(),
        port: 18799,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state1 = AppState::new(&cfg1).unwrap();
    let router1 = build_router(state1.clone());
    let paired1 = state1.store.pair_local(None, None).unwrap();

    // 1. Upload R1 -> playback 200 with exact WAV bytes.
    let rec_id = "0123456789abcdef01234567";
    let recorded_at_ms = (Utc::now().timestamp_millis() - 5000).to_string();
    let pcm: Vec<u8> = (0..1600)
        .flat_map(|i| ((if (i / 20) % 2 == 0 { 1000i16 } else { -1000i16 })).to_le_bytes())
        .collect();
    let expected_wav = memobaton_core::audio::encode_wav(&pcm);

    let up_resp = router1
        .clone()
        .oneshot(
            Request::post("/api/recordings?client=phone")
                .header("authorization", format!("Bearer {}", paired1.recording_token))
                .header("x-memobaton-instance-id", &paired1.instance_id)
                .header("recording-id", rec_id)
                .header("recorded-at-ms", &recorded_at_ms)
                .header("content-type", "application/octet-stream")
                .body(Body::from(pcm.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(up_resp.status(), StatusCode::NO_CONTENT);

    let audio_id: i64 = state1
        .store
        .with_conn(|c| {
            c.query_row("SELECT id FROM audio LIMIT 1", [], |r| r.get(0))
                .map_err(|e| memobaton_core::store::StoreError::Sqlite(e.to_string()))
        })
        .unwrap();

    let pb1 = router1
        .clone()
        .oneshot(
            Request::get(&format!("/api/recordings/{audio_id}/audio"))
                .header("authorization", format!("Bearer {}", paired1.console_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pb1.status(), StatusCode::OK);
    let pb1_bytes = pb1.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(pb1_bytes.as_ref(), expected_wav.as_slice());

    // Create backup, stop server1, restore to dst_dir.
    let manifest = memobaton_core::recovery::create_backup(&state1.store, &backup_dir).unwrap();
    state1.plugins.stop_all_workers();
    drop(router1);
    drop(state1);

    memobaton_core::recovery::restore_snapshot(
        std::path::Path::new(&manifest.path),
        &dst_dir,
    )
    .unwrap();

    let cfg2 = ServerConfig {
        data_dir: dst_dir.clone(),
        host: "127.0.0.1".into(),
        port: 18800,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state2 = AppState::new(&cfg2).unwrap();
    let router2 = build_router(state2.clone());

    // P0-2: pre-restore tokens MUST return 401 over HTTP!
    let old_st = router2
        .clone()
        .oneshot(
            Request::get("/api/status")
                .header("authorization", format!("Bearer {}", paired1.console_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(old_st.status(), StatusCode::UNAUTHORIZED);
    let old_up = router2
        .clone()
        .oneshot(
            Request::post("/api/recordings?client=phone")
                .header("authorization", format!("Bearer {}", paired1.recording_token))
                .header("x-memobaton-instance-id", &paired1.instance_id)
                .header("recording-id", rec_id)
                .header("recorded-at-ms", &recorded_at_ms)
                .body(Body::from(pcm.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(old_up.status(), StatusCode::UNAUTHORIZED);

    // Re-issue local tokens via pair_local.
    let paired2 = state2
        .store
        .pair_local(Some(&paired1.console_token), Some(&paired1.recording_token))
        .unwrap();
    assert_ne!(paired2.console_token, paired1.console_token);
    assert_ne!(paired2.recording_token, paired1.recording_token);

    // P0-3 step 2: playback 404 BEFORE re-upload (SQLite-only restore).
    let pb_before = router2
        .clone()
        .oneshot(
            Request::get(&format!("/api/recordings/{audio_id}/audio"))
                .header("authorization", format!("Bearer {}", paired2.console_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pb_before.status(), StatusCode::NOT_FOUND);

    // Re-upload R1 with new recorder-local token -> 204 -> playback NOW 200 with exact WAV bytes.
    let reup = router2
        .clone()
        .oneshot(
            Request::post("/api/recordings?client=phone")
                .header("authorization", format!("Bearer {}", paired2.recording_token))
                .header("x-memobaton-instance-id", &paired2.instance_id)
                .header("recording-id", rec_id)
                .header("recorded-at-ms", &recorded_at_ms)
                .header("content-type", "application/octet-stream")
                .body(Body::from(pcm.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reup.status(), StatusCode::NO_CONTENT);

    let pb_after = router2
        .clone()
        .oneshot(
            Request::get(&format!("/api/recordings/{audio_id}/audio"))
                .header("authorization", format!("Bearer {}", paired2.console_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pb_after.status(), StatusCode::OK);
    let pb_after_bytes = pb_after.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(pb_after_bytes.as_ref(), expected_wav.as_slice());

    // P0-3 step 3: re-upload R1 with different PCM -> 409 and WAV bytes unchanged.
    let mut bad_pcm = pcm.clone();
    bad_pcm.extend_from_slice(&[0x00, 0x01]);
    let conf = router2
        .clone()
        .oneshot(
            Request::post("/api/recordings?client=phone")
                .header("authorization", format!("Bearer {}", paired2.recording_token))
                .header("x-memobaton-instance-id", &paired2.instance_id)
                .header("recording-id", rec_id)
                .header("recorded-at-ms", &recorded_at_ms)
                .header("content-type", "application/octet-stream")
                .body(Body::from(bad_pcm))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conf.status(), StatusCode::CONFLICT);
    let pb_still = router2
        .clone()
        .oneshot(
            Request::get(&format!("/api/recordings/{audio_id}/audio"))
                .header("authorization", format!("Bearer {}", paired2.console_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pb_still.status(), StatusCode::OK);
    let pb_still_bytes = pb_still.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(pb_still_bytes.as_ref(), expected_wav.as_slice());

    // P0-3 step 4: DELETE recording -> playback 404 -> re-upload R1 -> 204 -> STILL 404, audio count 0, WAV not recreated!
    let rel_path: String = state2
        .store
        .with_conn(|c| {
            c.query_row("SELECT path FROM audio WHERE id = ?1", [audio_id], |r| r.get(0))
                .map_err(|e| memobaton_core::store::StoreError::Sqlite(e.to_string()))
        })
        .unwrap();
    let wav_disk_path = state2.store.audio_dir.join(&rel_path);
    assert!(wav_disk_path.is_file());

    let del_resp = router2
        .clone()
        .oneshot(
            Request::delete(&format!("/api/recordings/{audio_id}"))
                .header("authorization", format!("Bearer {}", paired2.console_token))
                .header("x-memobaton-admin", "1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    assert!(!wav_disk_path.exists());

    let reup_del = router2
        .clone()
        .oneshot(
            Request::post("/api/recordings?client=phone")
                .header("authorization", format!("Bearer {}", paired2.recording_token))
                .header("x-memobaton-instance-id", &paired2.instance_id)
                .header("recording-id", rec_id)
                .header("recorded-at-ms", &recorded_at_ms)
                .header("content-type", "application/octet-stream")
                .body(Body::from(pcm.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reup_del.status(), StatusCode::NO_CONTENT);

    let pb_del = router2
        .clone()
        .oneshot(
            Request::get(&format!("/api/recordings/{audio_id}/audio"))
                .header("authorization", format!("Bearer {}", paired2.console_token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pb_del.status(), StatusCode::NOT_FOUND);
    let audio_count: i64 = state2
        .store
        .with_conn(|c| {
            c.query_row("SELECT COUNT(*) FROM audio", [], |r| r.get(0))
                .map_err(|e| memobaton_core::store::StoreError::Sqlite(e.to_string()))
        })
        .unwrap();
    assert_eq!(audio_count, 0);
    assert!(!wav_disk_path.exists());

    state2.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn first_agent_connection_survives_restart_without_conversations() {
    async fn activity(router: &axum::Router) -> Value {
        let (status, _, body) = send_json(
            router,
            Request::get("/api/admin/agents/activity")
                .header("authorization", "Bearer local-owner")
                .body(Body::empty()).unwrap(),
        ).await;
        assert_eq!(status, StatusCode::OK);
        body["agents"].clone()
    }
    async fn connect(router: &axum::Router, key: &str, method: &str) -> (StatusCode, Value) {
        let (status, _, body) = send_json(
            router,
            Request::post("/mcp")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .body(Body::from(json!({"jsonrpc":"2.0","method":method,"id":1}).to_string())).unwrap(),
        ).await;
        (status, body)
    }
    let dir = temp_dir("agent-seen");
    let cfg = ServerConfig { data_dir: dir.clone(), require_token: true, ..Default::default() };
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());
    let store = &state.store;
    store.insert_token("owner", "local-owner", &["owner"], "desktop-console").unwrap();
    store.insert_token_ex("phone", "local-device", &["memory:read"], "mobile", "pair-link:mobile_client", "").unwrap();
    store.insert_token_ex("recorder-local", "local-recorder", &["transcript:write"], "recorder", "pair-local", "").unwrap();
    store.insert_token("old", "old-key", &["memory:read"], "codex").unwrap();
    assert_eq!(activity(&router).await[3]["connection_seen"], false);
    let (st, _, _) = send_json(&router, Request::get("/api/admin/agents/activity")
        .header("authorization", "Bearer old-key").body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let (st, _, _) = send_json(&router, Request::post("/api/context/get_my_permissions")
        .header("authorization", "Bearer old-key").header("content-type", "application/json")
        .body(Body::from("{}")).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(connect(&router, "wrong", "initialize").await.0, StatusCode::UNAUTHORIZED);
    assert!(connect(&router, "old-key", "unknown").await.1["error"].is_object());
    for key in ["local-owner", "local-device", "local-recorder"] {
        assert_eq!(connect(&router, key, "initialize").await.0, StatusCode::OK);
    }
    let markers = || store.with_conn(|conn| Ok(conn.query_row(
        "SELECT count(*) FROM app_kv WHERE key LIKE 'agent.connected.%'", [], |r| r.get::<_, i64>(0)
    )?)).unwrap();
    assert_eq!(markers(), 0);
    assert_eq!(activity(&router).await[3]["connection_seen"], false);
    assert!(connect(&router, "old-key", "initialize").await.1["result"].is_object());
    assert_eq!(markers(), 1);
    // Simulate a pre-upgrade report that has no transport activity or marker.
    store.insert_token("legacy", "legacy-key", &["memory:write", "project:photo"], "agent").unwrap();
    let legacy = store.verify_token("legacy-key").unwrap().unwrap();
    store.handoff(&legacy, "report", &json!({
        "project_id":"photo","session_id":"demo","message_id":"1",
        "turn":{"source":"original","user":"fixture","reply":"ok"}
    })).unwrap();
    assert_eq!(markers(), 1);
    let writes = || store.with_conn(|conn| Ok(conn.total_changes())).unwrap();
    let first = writes();
    assert_eq!(connect(&router, "old-key", "ping").await.0, StatusCode::OK);
    assert_eq!(writes(), first);
    let rows = activity(&router).await;
    assert_eq!(rows[3]["connection_seen"], true);
    assert!(rows[3]["observed"]["last_connected"].is_string());
    state.plugins.stop_all_workers();
    drop(router);
    drop(state);

    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());
    let rows = activity(&router).await;
    assert_eq!(rows[3]["connection_seen"], true);
    assert!(rows[3]["observed"]["last_connected"].is_null());
    assert_eq!(rows[4]["connection_seen"], true);
    assert!(rows[4]["observed"]["last_connected"].is_null());
    state.store.revoke_token("legacy").unwrap();
    state.store.revoke_token("old").unwrap();
    state.store.insert_token("new", "new-key", &["memory:read"], "codex").unwrap();
    let rows = activity(&router).await;
    assert_eq!(rows[3]["authorized"], false);
    assert_eq!(rows[5]["connection_seen"], false);
    let (st, _, _) = send_json(&router, Request::get("/api/skill/tools")
        .header("authorization", "Bearer new-key").body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(activity(&router).await[5]["connection_seen"], true);
    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn oauth_discovery_requires_auth_and_explicit_issuer_on_wildcard_bind() {
    for (bind, require_token) in [("0.0.0.0", true), ("127.0.0.1", false)] {
        let dir = temp_dir("oauth-issuer");
        let state = AppState::new(&ServerConfig {
            data_dir: dir.clone(),
            host: bind.into(),
            port: 18793,
            require_token,
            advertised_urls: vec!["https://mcp.example".into()],
            ..Default::default()
        }).unwrap();
        let router = build_router(state.clone());
        for host in ["mcp.example", "evil.example", "127.0.0.1:18793", "192.168.1.1:18793"] {
            let req = Request::get("/.well-known/oauth-authorization-server")
                .header("host", host)
                .body(Body::empty()).unwrap();
            let (status, _, data) = send_json(&router, req).await;
            if !require_token && host == "127.0.0.1:18793" {
                assert_eq!(status, StatusCode::NOT_FOUND);
            } else if require_token && host == "mcp.example" {
                assert_eq!(status, StatusCode::OK);
                assert_eq!(data["issuer"], "https://mcp.example");
            } else {
                assert!(matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN));
            }
        }
        state.plugins.stop_all_workers();
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[tokio::test]
async fn owner_shares_only_approved_scene_excerpt() {
    use memobaton_core::llm::MockLlmProvider;
    use std::sync::Arc;

    let dir = temp_dir("scene-share");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        require_token: true,
        ..Default::default()
    }).unwrap();
    state.plugins.stop_all_workers();
    let store = &state.store;
    let router = build_router(state.clone());
    store.insert_token("owner", "owner", &["owner"], "console").unwrap();
    store.insert_token("admin", "admin", &["admin"], "console").unwrap();
    let post = |token: &str, path: &str, body: Value, instance: &str| {
        send_json(&router, Request::post(path)
            .header("authorization", format!("Bearer {token}"))
            .header("x-memobaton-admin", "1")
            .header("x-memobaton-instance-id", instance)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())).unwrap())
    };
    let hub = state.instance_id.as_str();
    for p in ["Alpha", "Beta"] {
        let payload = json!({"id":p,"display_name":"同名项目"});
        assert_eq!(post("owner", "/api/projects", payload, hub).await.0, StatusCode::OK);
        store.insert_token(p, p, &["memory:read", "memory:cross_source", &format!("project:{p}")], "agent").unwrap();
    }
    let now = Utc::now() - Duration::minutes(5);
    store.commit_recording("private-mic", "test", "hash", "test.wav", now, &vec![0; 128000]).unwrap();
    let q = store.next_pending_transcription().unwrap().unwrap();
    store.complete_transcription(q.audio_id, q.source_id, &q.started_at, &q.ended_at, &[
        memobaton_core::asr::AsrUtterance {
            start_ms: 0, end_ms: 3000, text: "绝密原话".into(), language: None,
        },
    ]).unwrap();
    let model = |summary: &str| Arc::new(MockLlmProvider::fixed(
        "controlled", &json!({"summary":summary}).to_string(),
    ));
    let m = &state.organizer;
    m.set_provider_override(Some(model("周五交付绿色方案，私人部分")));
    assert_eq!(m.organize_now("manual").await.created_memories, 1);
    m.set_provider_override(None);
    let path = "/api/memories/m:1/share";
    let body = json!({"project_id":"Alpha","project_name":"同名项目","confirmed":true,
        "expected_summary":"周五交付绿色方案，私人部分","text":"周六交付绿色方案，补充验收！"});
    assert_eq!(post("Alpha", path, body.clone(), hub).await.0, StatusCode::FORBIDDEN);
    assert_eq!(post("owner", path, body.clone(), "other").await.0, StatusCode::CONFLICT);
    for (header, value, expected) in [
        ("x-memobaton-instance-id", hub, StatusCode::FORBIDDEN),
        ("x-memobaton-admin", "1", StatusCode::CONFLICT),
    ] {
        let req = Request::post(path)
            .header("authorization", "Bearer owner")
            .header(header, value)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())).unwrap();
        assert_eq!(send_json(&router, req).await.0, expected);
    }
    for (key, bad) in [
        ("confirmed", json!(false)), ("project_id", json!("")), ("project_id", json!("unknown")),
        ("project_name", json!("Beta")), ("text", json!("  ")), ("expected_summary", json!("old")),
        ("audio_id", json!(1)), ("transcript", json!("绝密原话")), ("segment_id", json!(1)),
    ] {
        let mut invalid = body.clone();
        invalid[key] = bad;
        assert!(post("owner", path, invalid, hub).await.0.is_client_error());
    }
    let recall = json!({"project_id":"Alpha","mode":"dialogue","query":"验收","hybrid":false});
    let search = "/api/context/recall";
    assert_eq!(post("Alpha", search, recall.clone(), hub).await.2["user_inputs"], json!([]));
    let (status, _, receipt) = post("owner", path, body.clone(), hub).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(receipt["duplicate"], false);
    let retry = post("owner", path, body.clone(), hub).await.2;
    assert_eq!(retry["duplicate"], true);
    assert_eq!(retry["material_id"], receipt["material_id"]);
    let organize = "/api/projects/Alpha/organize";
    assert_eq!(post("owner", organize, json!({}), hub).await.2["code"], "llm_not_configured");
    let hits = post("Alpha", search, recall.clone(), hub).await.2;
    assert_eq!(hits["user_inputs"].as_array().unwrap().len(), 1);
    assert_eq!(hits["user_inputs"][0]["text"], body["text"]);
    let evidence = json!({"project_id":"Alpha","material_id":receipt["material_id"]});
    let (status, _, item) = post("Alpha", "/api/context/get_evidence", evidence, hub).await;
    assert_eq!(status, StatusCode::OK);
    assert!(item.to_string().contains(body["text"].as_str().unwrap()));
    let other = json!({"project_id":"Beta","mode":"dialogue","hybrid":false});
    assert_eq!(post("Beta", search, other, hub).await.2["user_inputs"], json!([]));
    let deleted = json!({"project_id":"Alpha","mode":"dialogue","query":"私人部分","hybrid":false});
    assert_eq!(post("Alpha", search, deleted, hub).await.2["user_inputs"], json!([]));
    let raw = post("Alpha", "/api/context/get_handoff", json!({"project_id":"Alpha"}), hub).await.2;
    assert_eq!(raw["recent_turns"].as_array().unwrap().len(), 1);
    assert_eq!(raw["recent_turns"][0]["turn"]["user"], body["text"]);
    assert_eq!(raw["recent_turns"][0]["turn"]["source"], "paraphrase");
    // Under the 4-category model, `project:read` covers all projects (no per-project lock),
    // while personal voice memory (/api/memories/1) remains strictly FORBIDDEN.
    let private = Request::get("/api/memories/1")
        .header("authorization", "Bearer Alpha")
        .body(Body::empty()).unwrap();
    assert_eq!(send_json(&router, private).await.0, StatusCode::FORBIDDEN);
    assert_eq!(post("Beta", search, recall, hub).await.0, StatusCode::OK);
    m.set_provider_override(Some(model("项目交付结论")));
    assert_eq!(post("owner", organize, json!({}), hub).await.2["processed_materials"], 1);
    let handoff = post("Alpha", "/api/context/get_handoff", json!({"project_id":"Alpha"}), hub).await.2;
    assert_eq!(handoff["organized_summary"]["summary"], "项目交付结论");
    for private in ["周五", "私人部分", "绝密原话", "private-mic", "audio_id", "segment_id", "memory_id", "m:1"] {
        for view in [&item, &hits, &raw, &handoff] {
            assert!(!view.to_string().contains(private), "{view}");
        }
    }
    store.revoke_token("owner").unwrap();
    assert_eq!(post("owner", path, body, hub).await.0, StatusCode::UNAUTHORIZED);
    state.plugins.stop_all_workers();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn todo_sources_require_owner_and_the_selected_hub() {
    let mut hubs = Vec::new();
    for _ in 0..2 {
        let dir = temp_dir("todo-sources");
        let state = AppState::new(&ServerConfig {
            data_dir: dir.clone(),
            require_token: true,
            ..Default::default()
        }).unwrap();
        state.store.insert_token("owner", "local-owner", &["owner"], "console").unwrap();
        state.store.insert_token("agent", "agent", &["commitments:read", "commitments:write"], "mobile").unwrap();
        state.store.insert_token_ex("phone", "phone", &["commitments:read", "commitments:write"], "mobile", "pair-link:mobile_client", "").unwrap();
        hubs.push((dir, build_router(state.clone()), state));
    }
    let settings = "/api/admin/todo-sources";
    let (a,b) = (&hubs[0], &hubs[1]);
    let put = |who: &str, instance: &str, admin: &str| Request::put(settings)
        .header("authorization", format!("Bearer {who}"))
        .header("x-memobaton-instance-id", instance)
        .header("x-memobaton-admin", admin)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"source":"agent","enabled":false}"#)).unwrap();
    let id = &a.2.instance_id;
    assert_eq!(send_json(&a.1, put("agent", id, "1")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(send_json(&a.1, put("local-owner", id, "0")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(send_json(&b.1, put("local-owner", id, "1")).await.0, StatusCode::CONFLICT);
    let (_, _, body) = send_json(&a.1, put("local-owner", id, "1")).await;
    assert_eq!(body, json!({"agent":false, "voice":true}));
    assert_eq!(b.2.store.todo_sources().unwrap(), json!({"agent":true,"voice":true}));
    for (hub, who, allowed) in [(a,"agent",false),(b,"agent",true),(a,"phone",true),(a,"local-owner",true)] {
        let req = Request::post("/api/todos")
            .header("authorization", format!("Bearer {who}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"title":"test"}"#)).unwrap();
        let (status, _, _) = send_json(&hub.1, req).await;
        assert_eq!(status.is_success(), allowed, "{who} {status}");
    }
    for (dir, _, state) in hubs {
        state.plugins.stop_all_workers();
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authorized_recorders_default_to_intake_and_keep_old_denials() {
    use memobaton_core::ops;
    let dir = temp_dir("intake");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        require_token: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    state.store.insert_token("phone", "phone-key", &["transcript:write"], "recorder").unwrap();
    let router = build_router(state.clone());
    let now = Utc::now().timestamp_millis();
    let instance = state.instance_id.clone();
    let upload = |phone: bool, id: u8| {
        let mut req = Request::post(if phone { "/api/recordings?client=phone" } else { "/api/recordings" });
        if phone {
            req = req.header("authorization", "Bearer phone-key")
                .header("x-memobaton-instance-id", &instance);
        }
        req.header("recording-id", format!("{id:024x}"))
            .header("recorded-at-ms", (now - 60000 + i64::from(id) * 1000).to_string())
            .body(Body::from(vec![id; 3200])).unwrap()
    };
    let list = || Request::get("/api/admin/listening/sources").body(Body::empty()).unwrap();
    let (status, _, sources) = send_json(&router, list()).await;
    assert_eq!(status, StatusCode::OK);
    let items = sources["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["local"], true);
    assert_eq!(items[1]["name"], "phone");
    assert!(items.iter().all(|s| s["paused"] == false));
    let local = tokio::spawn({
        let r = router.clone();
        let req = upload(false, 1);
        async move { send_json(&r, req).await.0 }
    });
    assert_eq!(send_json(&router, upload(true, 1)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(local.await.unwrap(), StatusCode::NO_CONTENT);
    assert_eq!(state.store.counts().unwrap().audio, 2);

    ops::set_listening_paused(&state.store, true, Some("meeting")).unwrap();
    state.store.set_kv("listening.source_paused.phone", "1").unwrap();
    state.plugins.stop_all_workers();
    drop(router);
    drop(state);
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());
    for phone in [false, true] {
        assert_eq!(send_json(&router, upload(phone, 2)).await.2["code"], "recording_paused");
    }
    ops::set_listening_paused(&state.store, false, None).unwrap();
    assert_eq!(send_json(&router, upload(false, 2)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(send_json(&router, upload(true, 2)).await.2["code"], "recording_paused");
    state.store.set_kv("listening.source_paused.phone", "0").unwrap();
    for id in [2, 2, 3] {
        assert_eq!(send_json(&router, upload(true, id)).await.0, StatusCode::NO_CONTENT);
    }
    state.plugins.disable("capture_http").unwrap();
    for phone in [false, true] {
        assert_eq!(send_json(&router, upload(phone, 4)).await.2["code"], "recording_disabled");
    }
    state.plugins.enable("capture_http").unwrap();
    state.store.revoke_token("phone").unwrap();
    assert_eq!(send_json(&router, upload(true, 4)).await.0, StatusCode::UNAUTHORIZED);
    let sources = send_json(&router, list()).await.2;
    assert_eq!(sources["items"].as_array().unwrap().len(), 1);
    assert_eq!(sources["items"][0]["local"], true);
    let counts = state.store.counts().unwrap();
    assert_eq!((counts.audio, counts.recording_receipts), (5, 5));
    state.plugins.stop_all_workers();
    drop(router);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn permanent_delete_memory_purges_linked_recording_and_blocks_restore() {
    let dir = temp_dir("perm_delete_mem");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18799,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    state
        .store
        .insert_token("owner", "tok_perm_owner", &["owner"], "console")
        .unwrap();
    let now = Utc::now();
    let pcm = vec![0u8; 3200];
    let wav = state.store.audio_dir.join("perm1.wav");
    memobaton_core::audio::write_wav_synced(&wav, &pcm).unwrap();
    let memobaton_core::store::SaveRecordingOutcome::Saved { audio_id } = state
        .store
        .commit_recording("phone", "perm-rec-0001", "dig", "perm1.wav", now, &pcm)
        .unwrap()
    else {
        panic!("expected saved");
    };
    let src_id: i64 = state
        .store
        .with_conn(|c| {
            c.query_row("SELECT source_id FROM audio WHERE id=?1", [audio_id], |r| r.get(0))
                .map_err(memobaton_core::store::StoreError::from)
        })
        .unwrap();
    let seg_id = state
        .store
        .complete_transcription(
            audio_id,
            src_id,
            &memobaton_core::store::to_iso(now),
            &memobaton_core::store::to_iso(now),
            &[memobaton_core::asr::AsrUtterance {
                start_ms: 0,
                end_ms: 100,
                text: "永久删除录音转写验证".into(),
                language: Some("zh".into()),
            }],
        )
        .unwrap()[0];
    let mid = state
        .store
        .insert_memory("phone", "device", "conversation", "永久删除记忆正文", Some("测试"), now)
        .unwrap();
    state
        .store
        .with_conn_mut(|c| {
            c.execute(
                "INSERT INTO voice_evidence(memory_id,segment_id) VALUES(?1,?2)",
                [mid, seg_id],
            )?;
            Ok(())
        })
        .unwrap();

    let router = build_router(state.clone());
    let (st, _, b) = send_json(
        &router,
        Request::delete(format!("/api/memories/m:{mid}"))
            .header("authorization", "Bearer tok_perm_owner")
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"permanent":true}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "body={b}");
    assert_eq!(b["permanent"], true);
    assert_eq!(b["deleted_segments"], 1);
    assert_eq!(b["deleted_audio"], 1);
    assert_eq!(b["audio_files_deleted"], 1);
    assert!(!wav.exists());
    assert!(state.store.get_recording(audio_id).unwrap().is_none());

    let (st_restore, _, _) = send_json(
        &router,
        Request::post(format!("/api/memories/m:{mid}/restore"))
            .header("authorization", "Bearer tok_perm_owner")
            .header("x-memobaton-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_ne!(st_restore, StatusCode::OK);
    assert_eq!(state.store.counts().unwrap().memories, 0);

    state.plugins.stop_all_workers();
    drop(router);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}
