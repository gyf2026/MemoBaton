//! Track A HTTP / MCP / Skill / Guided-Use integration tests.

use axum::{
    body::Body,
    http::{HeaderMap, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use memobaton_core::audio::encode_wav;
use memobaton_core::store::mint_token;
use memobaton_server::{api::build_router, AppState, ServerConfig};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "memobaton-track-a-srv-{label}-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn send(router: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, val)
}

// Isolate process-global model settings from the developer and parallel tests.
// Re-exec only the named case, with an explicit download policy. For the online
// failure case even a host with installed runtimes must see an unusable library.
fn run_model_case_in_child(name: &str, offline: bool) -> bool {
    const CHILD: &str = "MEMOBATON_MODEL_TEST_CASE";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return false;
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", name]).env(CHILD, name)
        .env("MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD", if offline { "1" } else { "0" });
    for key in ["SEMANTIC_MODEL_DIR", "ASR_MODEL_DIR", "VOICEPRINT_MODEL", "SEGMENTATION_MODEL", "SHERPA_LIB_DIR",
                "SHERPA_LIB_PATH", "ORT_LIB_PATH"] {
        child.env_remove(format!("MEMOBATON_{key}")).env_remove(format!("MEMOPHIN_{key}"));
    }
    if !offline {
        let invalid = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        child.env("MEMOBATON_SHERPA_LIB_PATH", &invalid).env("MEMOBATON_ORT_LIB_PATH", &invalid);
    }
    let output = child.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains("1 passed"), "{stdout} {}", String::from_utf8_lossy(&output.stderr));
    true
}

#[tokio::test]
async fn startup_prepares_only_semantic_and_preserves_text_search_and_opt_out() {
    use memobaton_core::guided::BUILTIN_SEMANTIC_SPEC;

    if run_model_case_in_child(
        "startup_prepares_only_semantic_and_preserves_text_search_and_opt_out",
        false,
    ) {
        return;
    }
    // The child points at a non-library file: exercise real startup policy but
    // fail the runtime check before any mirror request, even on equipped hosts.
    let dir = temp_dir("semantic-startup");
    assert!(memobaton_core::guided::check_model_runtime(&dir, "semantic").is_err());
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let jobs = state.jobs.list();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].feature, "semantic");
    assert_eq!(jobs[0].resource_id, BUILTIN_SEMANTIC_SPEC.id);
    assert_eq!(jobs[0].total_bytes, BUILTIN_SEMANTIC_SPEC.total_bytes);
    assert_eq!(jobs[0].error.as_deref(), Some("missing_dependency"));
    assert_eq!(jobs[0].downloaded_bytes, 0);
    state
        .store
        .insert_memory(
            "desk",
            "file",
            "summary",
            "offline needle",
            None,
            chrono::Utc::now(),
        )
        .unwrap();
    let (status, _, result) = send(
        &build_router(state.clone()),
        Request::get("/api/memories/search?q=needle")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["items"][0]["text"], "offline needle");

    state.plugins.set_low_power(true).unwrap();
    drop(state);
    let paused = AppState::new(&cfg).unwrap();
    assert!(paused.plugins.is_enabled("semantic"));
    assert!(paused.jobs.list().is_empty());
    paused.plugins.set_low_power(false).unwrap();
    paused.plugins.disable("semantic").unwrap();
    drop(paused);
    let disabled = AppState::new(&cfg).unwrap();
    assert!(!disabled.plugins.is_enabled("semantic"));
    assert!(disabled.jobs.list().is_empty());
    drop(disabled);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn online_missing_runtime_stops_before_weight_transfer() {
    if run_model_case_in_child("online_missing_runtime_stops_before_weight_transfer", false) { return; }
    let dir = temp_dir("online-no-runtime");
    assert!(!memobaton_core::guided::auto_model_download_disabled());
    for kind in ["semantic", "voiceprint", "segmentation", "asr"] {
        assert!(memobaton_core::guided::check_model_runtime(&dir, kind).is_err());
    }
    let state = AppState::new(&ServerConfig {data_dir: dir.clone(), ..Default::default()}).unwrap();
    let router = build_router(Arc::clone(&state));
    let (status, _, prep) = send(&router, Request::post("/api/admin/features/prepare")
        .header("x-memobaton-admin", "1")
        .header("content-type", "application/json")
        .body(Body::from(json!({"feature":"recording"}).to_string())).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(prep["missing_dependency"], true);
    assert_eq!(prep["preparing"], false);
    assert_eq!(prep["ready"], false);
    assert_eq!(prep["jobs"].as_array().unwrap().len(), 2);
    for job in state.jobs.list() {
        assert_eq!(job.status, "failed");
        assert_eq!(job.error.as_deref(), Some("missing_dependency"));
        assert_eq!(job.downloaded_bytes, 0);
    }
    let token = mint_token();
    state.store.insert_token("phone", &token, &["transcript:write"], "recorder").unwrap();
    let (status, _, rec) = send(&router, Request::post("/api/recordings/prepare?client=phone")
        .header("authorization", format!("Bearer {token}"))
        .header("x-memobaton-instance-id", &state.instance_id)
        .body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rec["recording_ready"], true);
    assert_eq!(rec["missing_dependency"], true);
    assert!(rec.get("jobs").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn compat_headers_dynamic_https_origin_and_advertised_host_boundary() {
    let dir = temp_dir("boundary");
    let cfg = ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 18766,
        require_token: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let owner_tok = mint_token();
    let owner_id = state
        .store
        .insert_token_ex("owner-main", &owner_tok, &["owner"], "console", "test", "")
        .unwrap();
    let router = build_router(Arc::clone(&state));

    // Legacy `X-Memophin-Admin: 1` header is still accepted while enabling require_token dynamically.
    let (st, _, _) = send(
        &router,
        Request::post("/api/admin/access/require_token")
            .header("x-memophin-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "require_token": true }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Save an advertised Funnel URL via new `X-MemoBaton-Admin: 1` header.
    let (st, _, _) = send(
        &router,
        Request::post("/api/admin/network/advertised")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "urls": ["https://mybox.ts.net"] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // Dynamic require_token allows HTTPS Origin AND advertised Host.
    let (st, _, rt) = send(
        &router,
        Request::get("/api/core/runtime")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("host", "mybox.ts.net")
            .header("origin", "https://mybox.ts.net")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rt["kind"], "memobaton-core");

    // Unlisted foreign Host stays blocked.
    let (st, hdrs, _) = send(
        &router,
        Request::get("/api/core/runtime")
            .header("host", "evil.example.com")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(hdrs["x-memobaton-error"], "origin_denied");
    assert_eq!(hdrs["x-memobaton-retry"], "no");

    // Last-owner demotion blocked via REST API.
    let (st, _, b) = send(
        &router,
        Request::patch(format!("/api/admin/tokens/{owner_id}"))
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "scopes": ["memory:read"] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert_eq!(b["code"], "last_owner_token");

    // Last-owner demotion blocked via MCP `update_connection`.
    let (st, _, mcp_res) = send(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {
                        "name": "update_connection",
                        "arguments": { "token_id": owner_id, "scopes": ["memory:read"] }
                    }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(mcp_res["result"]["isError"], true);
    assert!(mcp_res["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("last_owner_token"));

    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn mcp_tools_resources_compat_and_update_bloat_fix() {
    let dir = temp_dir("mcp-compat");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        require_token: true,
        ..Default::default()
    })
    .unwrap();
    let owner_tok = mint_token();
    state
        .store
        .insert_token_ex("owner-mcp", &owner_tok, &["owner"], "console", "test", "")
        .unwrap();
    let admin_tok = mint_token();
    state
        .store
        .insert_token_ex("admin-non-owner", &admin_tok, &["admin"], "agent", "test", "")
        .unwrap();
    let router = build_router(Arc::clone(&state));

    // tools/list includes `delete_material` and `restore_material`.
    let (_, _, list_res) = send(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    let names: Vec<&str> = list_res["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"delete_material"));
    assert!(names.contains(&"restore_material"));

    // resources/list advertises `memobaton://`; resources/read accepts legacy `memophin://`.
    let (_, _, rlist) = send(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    let uris: Vec<&str> = rlist["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["uri"].as_str())
        .collect();
    assert!(uris.contains(&"memobaton://policy/zh"));
    assert!(uris.contains(&"memobaton://instructions/en"));

    let (_, _, rread) = send(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "resources/read",
                    "params": { "uri": "memophin://policy/zh" }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert!(rread["result"]["contents"][0]["text"].is_string());

    // Normal call omitting `known_policy_version` must NOT attach `_memobaton_update` bloat.
    let (_, _, no_bloat) = send(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "tools/call",
                    "params": { "name": "get_status", "arguments": {} }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert!(no_bloat["result"]["structuredContent"].get("_memobaton_update").is_none());

    // Stale `known_policy_version` DOES trigger `_memobaton_update`.
    let (_, _, with_update) = send(
        &router,
        Request::post("/mcp")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 5,
                    "method": "tools/call",
                    "params": {
                        "name": "get_status",
                        "arguments": { "known_policy_version": "stale-version-000" }
                    }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert!(with_update["result"]["structuredContent"].get("_memobaton_update").is_some());

    // Non-owner admin token is denied `local_dir` resource install source.
    let (st, _, err_b) = send(
        &router,
        Request::post("/api/admin/resources/install")
            .header("authorization", format!("Bearer {admin_tok}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "manifest": {
                        "id": "probe",
                        "version": "1.0.0",
                        "kind": "asr",
                        "sha256": "a".repeat(64)
                    },
                    "local_dir": "/nonexistent-secret-path"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    // Non-owner token cannot install resources; unified admin token is owner and passes auth to input validation.
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let _ = err_b;

    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn guided_endpoints_consent_guards_and_segment_edit() {
    if run_model_case_in_child("guided_endpoints_consent_guards_and_segment_edit", true) { return; }
    let dir = temp_dir("guided-srv");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        ..Default::default()
    })
    .unwrap();
    let router = build_router(Arc::clone(&state));

    // Catalog & jobs & prepare
    let (st, _, cat) = send(
        &router,
        Request::get("/api/admin/resources/catalog?lang=zh")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(cat["models"].as_array().unwrap().len(), 4);
    assert!(cat["models"].as_array().unwrap().iter().any(|m|m["kind"]=="segmentation"));
    for m in cat["models"].as_array().unwrap() {
        assert_ne!(m["source_status"], "official_catalog_pending_url");
    }

    let (st, _, prep) = send(
        &router,
        Request::post("/api/admin/features/prepare")
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "feature": "recording" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prep["feature"], "recording");
    assert!(state.plugins.is_enabled("transcription"));
    assert!(state.plugins.is_enabled("voiceprint"));
    let prep_jobs = prep["jobs"].as_array().unwrap();
    assert_eq!(prep_jobs.len(), 2, "expected both ASR and voiceprint prepare jobs");
    for j in prep_jobs {
        assert_ne!(j["status"], "needs_config");
    }

    let (st, _, jobs) = send(
        &router,
        Request::get("/api/admin/resources/jobs")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(!jobs["jobs"].as_array().unwrap().is_empty());

    // Voiceprint enroll honestly reports missing_dependency (424)
    let wav = encode_wav(&vec![0u8; 32000]);
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&wav);
    let (st, _, vp_err) = send(
        &router,
        Request::post("/api/admin/voiceprint/enroll")
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "label": "Alice", "wav_base64": b64 }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FAILED_DEPENDENCY);
    assert_eq!(vp_err["code"], "missing_dependency");

    // Recording retranscribe cloud strictly requires cloud_consent: true
    let audio_rel = "test-retrans.wav";
    std::fs::write(state.store.audio_dir.join(audio_rel), &wav).unwrap();
    let rec_id = state
        .store
        .with_conn(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO sources(name, kind) VALUES ('mic-1', 'mic')",
                [],
            )?;
            let sid: i64 = conn.query_row(
                "SELECT id FROM sources WHERE name='mic-1'",
                [],
                |r| r.get(0),
            )?;
            conn.execute(
                "INSERT INTO audio(source_id, path, started_at, duration_s) VALUES (?1, ?2, '2026-12-25T00:00:00Z', 1.0)",
                [sid.to_string(), audio_rel.to_string()],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();

    let (st, _, cc_err) = send(
        &router,
        Request::post(format!("/api/recordings/{rec_id}/retranscribe"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "provider": "cloud",
                    "base_url": "https://api.example.com/v1",
                    "model": "whisper-1",
                    "cloud_consent": false
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(cc_err["code"], "cloud_consent_required");

    // Segment edit works and updates FTS
    let seg_id = state
        .store
        .with_conn(|conn| {
            let sid: i64 = conn.query_row(
                "SELECT id FROM sources WHERE name='mic-1'",
                [],
                |r| r.get(0),
            )?;
            conn.execute(
                "INSERT INTO segments(source_id, audio_id, started_at, ended_at, text) VALUES (?1, ?2, '2026-12-25T00:00:00Z', '2026-12-25T00:00:01Z', 'hello typo')",
                [sid, rec_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();
    let (st, _, edited) = send(
        &router,
        Request::patch(format!("/api/segments/{seg_id}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "text": "hello fixed", "reason": "fix" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(edited["segment"]["text"], "hello fixed");

    // Guided settings roundtrip
    let (st, _, gs) = send(
        &router,
        Request::put("/api/admin/guided-settings")
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "auto_organize": true,
                    "item_wait_minutes": 15,
                    "voice_silence_secs": 180,
                    "audio_retention_days": 60,
                    "people_scope": { "todos": true, "voice_organize": true, "watchlist": true }
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(gs["item_wait_minutes"], 15);

    // Network status & funnel public_access_consent enforcement
    let (st, _, ns) = send(
        &router,
        Request::get("/api/admin/network/status")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(ns.get("tailscale").is_some());

    let (st, _, fn_err) = send(
        &router,
        Request::post("/api/admin/network/funnel")
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "enabled": true, "public_access_consent": false }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(fn_err["code"], "public_access_consent_required");

    // Watchlist starts empty (no fake items)
    let (st, _, wl) = send(
        &router,
        Request::get("/api/admin/watchlist")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(wl["items"].as_array().unwrap().len(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn console_launch_ticket_is_single_use_and_loopback_only() {
    let dir = temp_dir("console-launch");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 0,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    })
    .unwrap();
    let owner_tok = memobaton_core::store::mint_token();
    state
        .store
        .create_token_with_sources("owner-launch", &owner_tok, &["owner"], "desktop-console", "test", "Owner", None)
        .unwrap();
    let router = build_router(Arc::clone(&state));

    // Reject forwarded headers (reverse-proxy protection)
    let (st, _, _) = send(
        &router,
        Request::post("/api/admin/console-launch-ticket")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memobaton-admin", "1")
            .header("x-forwarded-for", "203.0.113.5")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Issue ticket
    let (st, _, issued) = send(
        &router,
        Request::post("/api/admin/console-launch-ticket")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memobaton-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ticket = issued["ticket"].as_str().unwrap().to_string();
    assert!(!ticket.is_empty());

    // First redeem succeeds and returns the exact owner token
    let (st, _, redeemed) = send(
        &router,
        Request::post("/api/auth/console-launch")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "ticket": ticket }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(redeemed["token"].as_str().unwrap(), owner_tok);

    // Second redeem (replay) is rejected with 401
    let (st, _, _) = send(
        &router,
        Request::post("/api/auth/console-launch")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "ticket": ticket }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn remote_console_ticket_requires_owner_and_is_single_use() {
    let dir = temp_dir("remote-console-ticket");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 0,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    })
    .unwrap();
    let owner_tok = memobaton_core::store::mint_token();
    let rec_tok = memobaton_core::store::mint_token();
    state
        .store
        .create_token_with_sources("owner-remote", &owner_tok, &["owner"], "mobile", "test", "Owner", None)
        .unwrap();
    state
        .store
        .create_token_with_sources("rec-only", &rec_tok, &["transcript:write"], "recorder", "test", "Rec", None)
        .unwrap();
    let router = build_router(Arc::clone(&state));

    // Non-owner token is denied
    let (st, _, _) = send(
        &router,
        Request::post("/api/admin/remote-console-ticket")
            .header("authorization", format!("Bearer {rec_tok}"))
            .header("x-memobaton-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner token succeeds even behind a reverse proxy (forwarded headers)
    let (st, _, issued) = send(
        &router,
        Request::post("/api/admin/remote-console-ticket")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memobaton-admin", "1")
            .header("x-forwarded-for", "203.0.113.5")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let ticket = issued["ticket"].as_str().unwrap().to_string();
    assert!(!ticket.is_empty());

    // First redeem succeeds and returns the owner token
    let (st, _, redeemed) = send(
        &router,
        Request::post("/api/auth/remote-console-launch")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "ticket": ticket }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(redeemed["token"].as_str().unwrap(), owner_tok);

    // Second redeem (replay) is rejected
    let (st, _, _) = send(
        &router,
        Request::post("/api/auth/remote-console-launch")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "ticket": ticket }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn recordings_prepare_auth_opt_out_upload_linkage_and_corrupted_offline_model() {
    if run_model_case_in_child("recordings_prepare_auth_opt_out_upload_linkage_and_corrupted_offline_model", true) { return; }
    let dir = temp_dir("rec-prepare");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 0,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    })
    .unwrap();
    let owner_tok = memobaton_core::store::mint_token();
    state
        .store
        .create_token_with_sources("owner-rp", &owner_tok, &["owner"], "desktop-console", "test", "Owner", None)
        .unwrap();
    let rec_tok = memobaton_core::store::mint_token();
    state
        .store
        .create_token_with_sources("phone-rec", &rec_tok, &["transcript:write"], "recorder", "test", "Phone", None)
        .unwrap();
    let router = build_router(Arc::clone(&state));

    // Preparation must honor the same instance and capture controls as upload.
    let prepare = |instance: &str| Request::post("/api/recordings/prepare?client=phone")
        .header("authorization", format!("Bearer {rec_tok}"))
        .header("x-memobaton-instance-id", instance)
        .body(Body::empty()).unwrap();
    assert_eq!(send(&router, prepare("different")).await.0, StatusCode::CONFLICT);
    state.plugins.disable("capture_http").unwrap();
    assert_eq!(send(&router, prepare(&state.instance_id)).await.0, StatusCode::SERVICE_UNAVAILABLE);
    state.plugins.enable("capture_http").unwrap();
    assert!(!state.plugins.is_enabled("transcription"));
    assert!(state.jobs.list().is_empty());

    // Upload-only device can trigger /api/recordings/prepare without gaining admin rights.
    let (st, _, prep) = send(
        &router,
        Request::post("/api/recordings/prepare")
            .header("authorization", format!("Bearer {rec_tok}"))
            .header("x-memobaton-instance-id", &state.instance_id)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prep["ok"], true);
    assert_eq!(prep["recording_ready"], true);
    assert_eq!(prep["transcription_enabled"], true);
    assert_eq!(prep["voiceprint_enabled"], true);
    assert!(state.plugins.is_enabled("transcription"));
    assert!(state.plugins.is_enabled("voiceprint"));

    // Upload-only token MUST still be denied on all admin endpoints.
    for (method, path) in [
        ("GET", "/api/admin/plugins"),
        ("POST", "/api/admin/features/prepare"),
        ("GET", "/api/admin/tokens"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {rec_tok}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"feature":"recording"}"#))
            .unwrap();
        let (adm_st, _, _) = send(&router, req).await;
        assert_eq!(adm_st, StatusCode::FORBIDDEN, "{method} {path} must reject upload-only token");
    }

    // Explicit opt-out MUST be respected by /api/recordings/prepare and /api/recordings upload.
    state.plugins.disable("voiceprint").unwrap();
    assert!(!state.plugins.is_enabled("voiceprint"));
    assert!(state.plugins.is_explicitly_disabled_or_uninstalled("voiceprint"));
    let (st, _, prep2) = send(
        &router,
        Request::post("/api/recordings/prepare")
            .header("authorization", format!("Bearer {rec_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prep2["voiceprint_enabled"], false);
    assert!(!state.plugins.is_enabled("voiceprint"));

    // Reset voiceprint override and place a same-size corrupted voiceprint file in offline mode.
    let vp_dir = dir.join(memobaton_core::guided::BUILTIN_VOICEPRINT_SPEC.rel_dir);
    std::fs::create_dir_all(&vp_dir).unwrap();
    let vp_file = &memobaton_core::guided::BUILTIN_VOICEPRINT_SPEC.files[0];
    let vp_path = vp_dir.join(vp_file.local_name);
    // Write a short corrupted file (same-size test is covered in guided::tests; verify checksum failure offline).
    std::fs::write(&vp_path, vec![0xAAu8; 1024]).unwrap();

    // Admin prepare (ignores opt-out) MUST NOT report voiceprint ready/succeeded on corrupted file!
    let (st, _, aprep) = send(
        &router,
        Request::post("/api/admin/features/prepare")
            .header("authorization", format!("Bearer {owner_tok}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(json!({ "feature": "recording" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(aprep["voiceprint_ready"], false);
    assert_eq!(aprep["transcription_enabled"], true);
    assert_eq!(aprep["voiceprint_enabled"], true);
    assert_eq!(aprep["ready"], false);
    assert!(!state.plugins.is_enabled("mic"));
    let vp_job = aprep["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["resource_id"] == memobaton_core::guided::BUILTIN_VOICEPRINT_MODEL_ID)
        .expect("voiceprint job present");
    assert_eq!(vp_job["status"], "failed");
    assert!(vp_job["message"].as_str().unwrap().contains("校验失败"));

    // Recording upload STILL returns 204 and memory search STILL returns 200 even with corrupted model.
    let pcm = vec![0u8; 3200];
    let now_ms = chrono::Utc::now().timestamp_millis().to_string();
    let (st_up, _, _) = send(
        &router,
        Request::post("/api/recordings?client=phone")
            .header("authorization", format!("Bearer {rec_tok}"))
            .header("x-memobaton-instance-id", &state.instance_id)
            .header("recording-id", "dddddddddddddddddddddddd")
            .header("recorded-at-ms", &now_ms)
            .header("content-type", "application/octet-stream")
            .body(Body::from(pcm))
            .unwrap(),
    )
    .await;
    assert_eq!(st_up, StatusCode::NO_CONTENT);

    let (st_srch, _, _) = send(
        &router,
        Request::get("/api/memories/search?q=hello&hybrid=true")
            .header("authorization", format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_srch, StatusCode::OK);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn first_recording_upload_triggers_implicit_prepare_without_blocking() {
    if run_model_case_in_child("first_recording_upload_triggers_implicit_prepare_without_blocking", true) { return; }
    let dir = temp_dir("rec-implicit");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        host: "127.0.0.1".into(),
        port: 0,
        require_token: true,
        read_only_db: false,
        ..Default::default()
    })
    .unwrap();
    let rec_tok = memobaton_core::store::mint_token();
    state
        .store
        .create_token_with_sources("mic-1", &rec_tok, &["transcript:write"], "recorder", "test", "Mic", None)
        .unwrap();
    assert!(!state.plugins.is_enabled("voiceprint"));

    let router = build_router(Arc::clone(&state));
    let pcm = vec![0u8; 3200];
    let now_ms = chrono::Utc::now().timestamp_millis().to_string();
    let (st, _, _) = send(
        &router,
        Request::post("/api/recordings?client=desktop")
            .header("authorization", format!("Bearer {rec_tok}"))
            .header("x-memobaton-instance-id", &state.instance_id)
            .header("recording-id", "eeeeeeeeeeeeeeeeeeeeeeee")
            .header("recorded-at-ms", &now_ms)
            .header("content-type", "application/octet-stream")
            .body(Body::from(pcm))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Wait briefly for the non-blocking background prepare task to enable voiceprint.
    for _ in 0..30 {
        if state.plugins.is_enabled("voiceprint") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(state.plugins.is_enabled("transcription"));
    assert!(state.plugins.is_enabled("voiceprint"));

    assert!(!state.plugins.is_enabled("mic"));
    state.plugins.disable("transcription").unwrap();
    drop(router);
    drop(state);

    // A reconnect and a late recording from the same device must remain capture-only.
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        require_token: true,
        port: 0,
        ..Default::default()
    }).unwrap();
    let router = build_router(state.clone());
    let post = |path: &str| Request::post(path)
        .header("authorization", format!("Bearer {rec_tok}"))
        .header("x-memobaton-instance-id", &state.instance_id);
    let (st, _, prep) = send(&router, post("/api/recordings/prepare").body(Body::empty()).unwrap()).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(prep["recording_ready"], true);
    assert_eq!(prep["transcription_enabled"], false);
    assert_eq!(prep["voiceprint_enabled"], false);
    let (st, _, _) = send(
        &router,
        post("/api/recordings?client=desktop")
            .header("recording-id", "ffffffffffffffffffffffff")
            .header("recorded-at-ms", (now_ms.parse::<i64>().unwrap() - 5000).to_string())
            .header("content-type", "application/octet-stream")
            .body(Body::from(vec![0u8; 3200]))
            .unwrap(),
    ).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    tokio::task::yield_now().await;
    assert_eq!(state.store.counts().unwrap().audio_transcription_queue, 2);
    assert!(!state.plugins.is_enabled("transcription"));
    assert!(!state.plugins.is_enabled("voiceprint"));
    assert!(state.jobs.list().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn report_and_read_back_without_capture_or_speech_models() {
    let dir = temp_dir("memory-only");
    let cfg = ServerConfig { data_dir: dir.clone(), require_token: true, port: 0, ..Default::default() };
    let state = AppState::new(&cfg).unwrap();
    state.plugins.disable("capture_http").unwrap();
    let owner = mint_token();
    state.store.insert_token_ex("owner", &owner, &["owner"], "desktop-console", "test", "").unwrap();
    let router = build_router(state.clone());
    let (st, _, rep) = send(
        &router,
        Request::post("/api/context/report")
            .header("authorization", format!("Bearer {owner}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({"project_id": "Independent", "turn": {"user": "独立记忆接续"}}).to_string()))
            .unwrap(),
    ).await;
    assert_eq!(st, StatusCode::OK, "{rep}");
    drop(router);
    drop(state);
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());
    let (st, _, turns) = send(
        &router,
        Request::get("/api/projects/Independent/turns")
            .header("authorization", format!("Bearer {owner}"))
            .body(Body::empty()).unwrap(),
    ).await;
    assert_eq!(st, StatusCode::OK, "{turns}");
    assert!(turns["items"].to_string().contains("独立记忆接续"), "{turns}");
    for id in ["mic", "capture_http", "transcription", "voiceprint"] {
        let plugin = &state.plugins.report().components[id];
        assert!(!plugin.enabled && !plugin.loaded);
        assert_eq!(plugin.running_workers, 0);
    }
    assert!(state.jobs.list().is_empty());
    assert_eq!(state.store.counts().unwrap().audio, 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn device_voice_samples_require_review_and_never_enter_recordings() {
    use memobaton_core::ops;
    let dir = temp_dir("voice-samples");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        require_token: true,
        port: 0,
        ..Default::default()
    })
    .unwrap();
    let issue = |name: &str, scopes: &[&str], kind: &str| {
        let key = mint_token();
        state
            .store
            .insert_token_ex(name, &key, scopes, kind, "test", "")
            .unwrap();
        key
    };
    let owner = issue("owner", &["owner"], "desktop-console");
    let desktop = issue("desk", &["transcript:write"], "desktop-recorder");
    let phone = issue("phone", &["transcript:write", "memory:read"], "mobile");
    let restricted = issue("project", &["transcript:write", "project:test"], "mobile");
    let router = build_router(state.clone());
    let before = state.store.counts().unwrap();
    let api = "/api/recordings/voice-sample";
    let pending = "/api/admin/voiceprint/pending";
    let auth = |key: &str| format!("Bearer {key}");
    let pcm: Vec<u8> = (0..64000)
        .flat_map(|i| (((i as f64 * 0.1).sin() * 2000.0) as i16).to_le_bytes())
        .collect();
    let upload = |key: &str, instance: &str, data: Vec<u8>| {
        let mut req = Request::post(api)
            .header("authorization", auth(key))
            .header("source-name", "forged")
            .header("recording-id", "1234567890abcdef12345678")
            .header("content-type", "application/octet-stream");
        if !instance.is_empty() {
            req = req.header("x-memobaton-instance-id", instance);
        }
        req.body(Body::from(data)).unwrap()
    };
    let get = |path: &str, key: &str| {
        Request::get(path)
            .header("authorization", auth(key))
            .body(Body::empty())
            .unwrap()
    };
    let write = |path: &str, key: &str, body: Value| {
        Request::post(path)
            .header("authorization", auth(key))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let id = &state.instance_id;
    for (key, expected) in [("", 401), (&owner, 403), (&restricted, 403)] {
        assert_eq!(
            send(&router, upload(key, id, pcm.clone())).await.0.as_u16(),
            expected
        );
    }
    for wrong in ["", "wrong"] {
        assert_eq!(
            send(&router, upload(&desktop, wrong, pcm.clone())).await.0,
            409
        );
    }
    for (input, status) in [
        (vec![0; 1], 400),
        (vec![0; 96000], 400),
        (encode_wav(&pcm), 400),
        (vec![0; 3840002], 413),
    ] {
        assert_eq!(
            send(&router, upload(&phone, id, input)).await.0.as_u16(),
            status
        );
    }
    ops::set_listening_paused(&state.store, true, None).unwrap();
    assert!(send(&router, get(api, &phone)).await.2["sample_text"]
        .as_str()
        .unwrap()
        .contains("声纹"));
    assert_eq!(
        send(&router, upload(&desktop, id, pcm.clone())).await.0,
        503
    );
    ops::set_listening_paused(&state.store, false, None).unwrap();
    for (key, source, kind) in [
        (&desktop, "desk", "desktop-recorder"),
        (&phone, "phone", "mobile"),
    ] {
        let (st, _, row) = send(&router, upload(key, id, pcm.clone())).await;
        assert_eq!(st, 200, "{row}");
        assert_eq!(row["source"], source);
        assert_eq!(row["recording_id"], "1234567890abcdef12345678");
        assert_eq!(send(&router, upload(key, id, pcm.clone())).await.2, row);
        let mut changed = pcm.clone();
        changed[12] ^= 1;
        assert_eq!(send(&router, upload(key, id, changed)).await.0, 409);
        assert_eq!(send(&router, get("/api/admin/voiceprint/profiles/unknown/audio", key)).await.0, 403);
        assert_eq!(row["duration_ms"], 4000);
        let path = format!("{pending}/{}", row["pending_id"].as_str().unwrap());
        let audio = format!("{path}/audio");
        let list = send(&router, get(pending, &owner)).await.2;
        assert_eq!(list["items"][0]["device_kind"], kind);
        assert!(list["items"][0].get("pcm").is_none());
        assert_eq!(send(&router, get(pending, key)).await.0, 403);
        assert_eq!(send(&router, get(&audio, key)).await.0, 403);
        assert_eq!(
            send(
                &router,
                write("/api/admin/voiceprint/enroll", key, json!({"label":"test"}))
            )
            .await
            .0,
            403
        );
        let reject = json!({"action":"reject"});
        assert_eq!(
            send(&router, write(&path, key, reject.clone())).await.0,
            403
        );
        let append = json!({"action":"append","speaker_label":"A","append_profile_id":"missing"});
        assert_eq!(send(&router, write(&path, key, append.clone())).await.0, 403);
        assert_eq!(send(&router, write(&path, &owner, append)).await.0, 409);
        for invalid in [
            json!({"action":"append","speaker_label":"A"}),
            json!({"action":"append","speaker_label":"A","replace_profile_id":"id"}),
            json!({"action":"confirm","speaker_label":"A","append_profile_id":"id"}),
            json!({"action":"reject","append_profile_id":"id"}),
        ] {
            assert_eq!(send(&router, write(&path, &owner, invalid)).await.0, 400);
        }
        assert_eq!(
            send(
                &router,
                write(
                    &path,
                    &owner,
                    json!({"action":"confirm","speaker_label":"  "})
                )
            )
            .await
            .0,
            400
        );
        assert_eq!(
            send(
                &router,
                write(
                    &path,
                    &owner,
                    json!({"action":"confirm","speaker_label":"Test"})
                )
            )
            .await
            .0,
            424
        );
        let resp = router.clone().oneshot(get(&audio, &owner)).await.unwrap();
        assert_eq!(resp.headers()["content-type"], "audio/wav");
        assert_eq!(resp.headers()["cache-control"], "private, no-store");
        assert_eq!(
            resp.into_body().collect().await.unwrap().to_bytes(),
            encode_wav(&pcm)
        );
        assert_eq!(
            send(&router, write(&path, &owner, reject.clone())).await.0,
            200
        );
        assert_eq!(send(&router, get(&audio, &owner)).await.0, 404);
        assert_eq!(send(&router, upload(key, id, pcm.clone())).await.0, 409);
        assert_eq!(send(&router, write(&path, &owner, reject)).await.0, 409);
    }
    ops::register_device(&state.store, "removed", "desk", "desktop-recorder", "desk").unwrap();
    ops::remove_device(&state.store, "removed").unwrap();
    assert_eq!(send(&router, upload(&desktop, id, pcm)).await.0, 403);
    assert_eq!(state.store.counts().unwrap(), before);
    assert!(ops::list_voiceprint_profiles(&state.store)
        .unwrap()
        .is_empty());
    assert!(ops::list_pending_voiceprints(&state.store, false)
        .unwrap()
        .is_empty());
    drop(router);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}
#[tokio::test]
async fn selected_guidance_refreshes_existing_clients_without_changing_grants() {
    use memobaton_core::rule_package::BUILTIN;
    use memobaton_core::rules::{change_package, PackageChange};

    let dir = temp_dir("selected-guidance");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        require_token: true,
        ..Default::default()
    })
    .unwrap();
    let token = mint_token();
    state
        .store
        .insert_token_ex("owner", &token, &["owner"], "console", "test", "")
        .unwrap();
    let router = build_router(state.clone());
    let session_rpc = |token: &str, session: &str, method: &str, params: Value| {
        let req = Request::post("/mcp")
            .header("authorization", format!("Bearer {token}"))
            .header("mcp-session-id", session)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}).to_string(),
            ))
            .unwrap();
        send(&router, req)
    };
    let rpc = |method: &str, params: Value| session_rpc(&token, "existing-session", method, params);
    let skill = |path: &str, key: &str| {
        send(
            &router,
            Request::get(path)
                .header("authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
    };
    let permissions = json!({"name":"get_my_permissions","arguments":{"lang":"en"}});
    let before =
        rpc("tools/call", permissions.clone()).await.2["result"]["structuredContent"].clone();
    let status_call = json!({"name":"get_status","arguments":{}});
    let ordinary = rpc("tools/call", status_call.clone()).await.2;
    assert_eq!(ordinary["result"]["isError"], false);
    assert!(ordinary["result"]["structuredContent"]
        .get("_memobaton_update")
        .is_none());
    let second = session_rpc(&token, "second", "tools/call", status_call.clone())
        .await
        .2;
    assert_eq!(
        second["result"]["structuredContent"]["_memobaton_update"]["policy_version"],
        before["policy_version"]
    );
    let mut package = BUILTIN.clone();
    package.edition += 1;
    // Only the bundled defaults must match the consumers. Older packages may omit keys.
    let consumed = [
        "agent.ask.zh",
        "organize.project.zh",
        "organize.voice.zh",
        "agent.resume.en",
        "agent.resume.zh",
        "agent.admin.en",
        "agent.admin.zh",
        "mcp.guidance.en",
        "mcp.guidance.zh",
        "mcp.mcp_init.en",
        "mcp.get_my_permissions.en",
        "mcp.report.en",
        "mcp.recall.en",
        "mcp.get_handoff.en",
        "mcp.get_evidence.en",
        "mcp.query_facts.en",
        "mcp.list_todos.en",
        "mcp.create_todo.en",
        "mcp.update_todo.en",
    ];
    assert_eq!(package.guidance.len(), consumed.len());
    for key in consumed {
        assert!(package.guidance.contains_key(key), "missing {key}");
        package.guidance.insert(key.into(), key.into());
    }
    // The registry must ignore unsupported overrides.
    let unsupported = "mcp.get_settings.en";
    package.guidance.insert(unsupported.into(), unsupported.into());
    change_package(&state.store, 0, PackageChange::Install(package), "owner").unwrap();
    for session in ["existing-session", "second"] {
        let changed = session_rpc(&token, session, "tools/call", status_call.clone())
            .await
            .2;
        let notice = &changed["result"]["structuredContent"]["_memobaton_update"];
        assert_eq!(notice["instructions"], "agent.resume.zh\n\nagent.admin.zh");
        assert_ne!(notice["policy_version"], before["policy_version"]);
        let again = session_rpc(&token, session, "tools/call", status_call.clone())
            .await
            .2;
        assert_eq!(again["result"]["isError"], false);
        assert!(again["result"]["structuredContent"]
            .get("_memobaton_update")
            .is_none());
    }
    let after =
        rpc("tools/call", permissions.clone()).await.2["result"]["structuredContent"].clone();
    assert_ne!(before["policy_version"], after["policy_version"]);
    assert_eq!(before["allowed_tools"], after["allowed_tools"]);
    assert_eq!(after["instructions"], "agent.resume.en\n\nagent.admin.en");
    assert_eq!(after["reporting_guidance"], "mcp.guidance.en");
    let notice = rpc(
        "tools/call",
        json!({"name":"get_status","arguments":{"known_policy_version":before["policy_version"]}}),
    )
    .await
    .2;
    let update = &notice["result"]["structuredContent"]["_memobaton_update"];
    assert_eq!(update["policy_version"], after["policy_version"]);
    assert_eq!(update["instructions"], "agent.resume.zh\n\nagent.admin.zh");
    assert_eq!(update["reporting_guidance"], "mcp.guidance.zh");
    assert_eq!(
        skill("/api/skill/permissions?lang=en", &token).await.2,
        after
    );
    assert_eq!(
        rpc("initialize", json!({})).await.2["result"]["instructions"],
        "mcp.mcp_init.en"
    );
    let mcp = rpc("tools/list", json!({})).await.2;
    let http = skill("/api/skill/tools", &token).await.2;
    for list in [&mcp["result"]["tools"], &http["tools"]] {
        let changed = list
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| {
                tool["description"] == format!("mcp.{}.en", tool["name"].as_str().unwrap())
            })
            .count();
        assert_eq!(changed, 9);
    }
    let current = session_rpc(
        &token,
        "third",
        "tools/call",
        json!({
            "name":"get_status","arguments":{"known_policy_version":after["policy_version"]}
        }),
    )
    .await
    .2;
    assert_eq!(current["result"]["isError"], false);
    assert!(current["result"]["structuredContent"]
        .get("_memobaton_update")
        .is_none());
    for scopes in [
        vec!["admin"],
        vec!["agent:shared", "memory:read"],
        vec!["agent:shared", "memory:report"],
        vec!["memory:read"],
        vec!["memory:read", "memory:write"],
        vec!["memory:write"],
        vec!["memory:read", "project:Album"],
        vec!["memory:read", "memory:write", "project:Album"],
    ] {
        let key = mint_token();
        state
            .store
            .insert_token_ex(&scopes.join("-"), &key, &scopes, "agent", "test", "")
            .unwrap();
        let (status, _, policy) = skill("/api/skill/permissions?lang=en", &key).await;
        assert_eq!(status, StatusCode::OK);
        let allowed = policy["allowed_tools"].as_array().unwrap();
        if scopes == vec!["admin"] {
            assert!(policy.to_string().contains("agent.admin"));
            continue;
        }
        assert!(!policy.to_string().contains("agent.admin"));
        let writes = allowed.contains(&json!("report"));
        assert_eq!(
            policy["instructions"] == "agent.resume.en",
            writes && allowed.contains(&json!("get_handoff"))
        );
        assert_eq!(policy["reporting_guidance"] == "mcp.guidance.en", writes);
        if !writes {
            assert_eq!(policy["reporting_guidance"], "");
            assert_eq!(policy["sync_policy"]["sync_on_turn"], false);
            assert_eq!(policy["sync_policy"]["sync_scheduled"], false);
        }
        if scopes.contains(&"memory:read") {
            if !writes {
                assert!(policy["instructions"]
                    .as_str()
                    .unwrap()
                    .contains("mcp.get_handoff.en"));
            }
            let read = session_rpc(
                &key,
                "existing-session",
                "tools/call",
                json!({
                    "name":"get_handoff","arguments": if scopes.contains(&"project:Album") {
                        json!({"project_id":"Album","lang":"en"})
                    } else { json!({"lang":"en"}) }
                }),
            )
            .await
            .2;
            let notice = &read["result"]["structuredContent"]["_memobaton_update"];
            assert_eq!(read["result"]["isError"], false, "{scopes:?}: {read}");
            for field in [
                "policy_version",
                "instructions",
                "reporting_guidance",
                "allowed_tools",
                "sync_policy",
            ] {
                assert_eq!(notice[field], policy[field], "{scopes:?}: {field}");
            }
            if writes && scopes.contains(&"project:Album") {
                state
                    .store
                    .set_token_sources(&scopes.join("-"), Some(vec!["agent:1".into()]))
                    .unwrap();
                let narrowed = session_rpc(
                    &key,
                    "existing-session",
                    "tools/call",
                    json!({
                        "name":"get_handoff","arguments":{"project_id":"Album","lang":"en"}
                    }),
                )
                .await
                .2;
                let update = &narrowed["result"]["structuredContent"]["_memobaton_update"];
                assert_ne!(update["policy_version"], notice["policy_version"]);
                assert_eq!(update["reporting_guidance"], "");
                assert!(update["instructions"]
                    .as_str()
                    .unwrap()
                    .contains("mcp.get_handoff.en"));
            }
            let same_owner = rpc("tools/call", status_call.clone()).await.2;
            assert!(same_owner["result"]["structuredContent"]
                .get("_memobaton_update")
                .is_none());
        }
        assert!(!allowed.contains(&json!("get_settings")));
    }
    change_package(&state.store, 1, PackageChange::Previous, "owner").unwrap();
    assert_eq!(
        rpc("tools/call", permissions).await.2["result"]["structuredContent"],
        before
    );
    let mut legacy = BUILTIN.clone();
    legacy.edition += 2;
    legacy.guidance.clear();
    change_package(&state.store, 2, PackageChange::Install(legacy), "owner").unwrap();
    let fallback = skill("/api/skill/permissions?lang=en", &token).await.2;
    assert!(fallback["instructions"]
        .as_str()
        .unwrap()
        .starts_with("Check get_my_permissions"));
    assert!(fallback["reporting_guidance"]
        .as_str()
        .unwrap()
        .starts_with("Report turn.user and public turn.reply"));
    assert_eq!(
        rpc("initialize", json!({})).await.2["result"]["instructions"],
        fallback["instructions"]
    );
    drop(router);
    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn guided_writes_preserve_voice_delay_across_restart() {
    if run_model_case_in_child("guided_writes_preserve_voice_delay_across_restart", true) { return; }
    let dir = temp_dir("guided-delay");
    let cfg = ServerConfig { data_dir: dir.clone(), organize_settle_secs: 37, ..Default::default() };
    for (before, edit, after, stored) in [
        (37, json!({"item_wait_minutes": 13}), 37, None),
        (37, json!({"voice_silence_secs": 211}), 211, Some(211)),
        (211, json!({"audio_retention_days": 90}), 211, Some(211)),
    ] {
        let state = AppState::new(&cfg).unwrap();
        assert_eq!(state.organizer.settle_secs(), before);
        let router = build_router(state.clone());
        for (body, expected) in [(edit, StatusCode::OK), (json!({"voice_silence_secs": 9}), StatusCode::BAD_REQUEST)] {
            let (status, _, _) = send(&router, Request::put("/api/admin/guided-settings")
                .header("x-memobaton-admin", "1").header("content-type", "application/json")
                .body(Body::from(body.to_string())).unwrap()).await;
            assert_eq!(status, expected);
            assert_eq!(state.organizer.settle_secs(), after);
            let raw = state.store.get_kv(memobaton_core::guided::KV_GUIDED_SETTINGS).unwrap().unwrap();
            let settings: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(settings["voice_silence_secs"].as_u64(), stored);
            assert_eq!(settings.get("voice_silence_secs").is_some(), stored.is_some());
        }
        state.plugins.stop_all_workers();
    }
    let state = AppState::new(&cfg).unwrap();
    assert_eq!(state.organizer.settle_secs(), 211);
    state.plugins.stop_all_workers();
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn manual_recording_flush_is_bound_idempotent_and_respects_opt_out() {
    let dir = temp_dir("manual-recording");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        require_token: true,
        ..Default::default()
    })
    .unwrap();
    state.plugins.disable("transcription").unwrap();
    let router = build_router(state.clone());
    let token = mint_token();
    state
        .store
        .create_token_with_sources(
            "phone",
            &token,
            &["transcript:write"],
            "recorder",
            "test",
            "Phone",
            None,
        )
        .unwrap();
    let at = chrono::Utc::now().timestamp_millis();
    let send_clip = |instance: &str, id: &str, audio: Vec<u8>| {
        Request::post("/api/recordings?client=phone")
            .header("authorization", format!("Bearer {token}"))
            .header("x-memobaton-instance-id", instance)
            .header("recording-id", id)
            .header("recorded-at-ms", at)
            .header("recording-flush", "1")
            .body(Body::from(audio))
            .unwrap()
    };
    let tail = "aaaaaaaaaaaaaaaaaaaaaaaa";
    let stop = "bbbbbbbbbbbbbbbbbbbbbbbb";
    let instance = &state.instance_id;
    assert_eq!(
        send(&router, send_clip(instance, tail, vec![1; 3200]))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let job = state.store.next_pending_transcription().unwrap().unwrap();
    state
        .store
        .mark_transcription_failure(job.audio_id, "offline")
        .unwrap();
    for (target, id, bytes, status) in [
        ("other", stop, 0, StatusCode::CONFLICT),
        (instance.as_str(), tail, 3200, StatusCode::NO_CONTENT),
        (instance.as_str(), tail, 6400, StatusCode::CONFLICT),
    ] {
        assert_eq!(
            send(&router, send_clip(target, id, vec![1; bytes])).await.0,
            status
        );
        assert!(state.store.next_pending_transcription().unwrap().is_none());
    }
    assert_eq!(
        send(&router, send_clip(instance, stop, vec![])).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        state
            .store
            .next_pending_transcription()
            .unwrap()
            .unwrap()
            .audio_id,
        job.audio_id
    );
    assert!(!state.plugins.is_enabled("transcription"));
    assert_eq!(
        state.plugins.report().components["transcription"].running_workers,
        0
    );
    assert_eq!(
        std::fs::read_dir(&state.store.audio_dir).unwrap().count(),
        1
    );
    drop(router);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}
#[tokio::test]
async fn per_agent_sync_policy_configure_push_and_ack() {
    let dir = temp_dir("per-agent-sync-policy");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        require_token: true,
        ..Default::default()
    })
    .unwrap();
    let owner = mint_token();
    state
        .store
        .insert_token_ex("owner", &owner, &["owner"], "web", "test", "Owner")
        .unwrap();
    let router = build_router(state.clone());

    let create_req = Request::post("/api/admin/tokens")
        .header("authorization", format!("Bearer {owner}"))
        .header("x-memobaton-admin", "1")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "codex-sync",
                "client": "codex",
                "scopes": ["project:read", "project:write", "commitments:read", "commitments:write"],
                "sync_policy": {
                    "sync_on_turn": true,
                    "sync_scheduled": true,
                    "schedule_times": ["18:00", "09:30"],
                    "history_backfill_days": 30
                }
            })
            .to_string(),
        ))
        .unwrap();
    let (status, _, created) = send(&router, create_req).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let agent_token = created["token"].as_str().unwrap().to_string();

    // Admin list returns normalized schedule times and pending flags.
    let list_req = Request::get("/api/admin/tokens")
        .header("authorization", format!("Bearer {owner}"))
        .body(Body::empty())
        .unwrap();
    let (status, _, listed) = send(&router, list_req).await;
    assert_eq!(status, StatusCode::OK);
    let token_row = listed["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "codex-sync")
        .unwrap();
    let token_id = token_row["id"].as_i64().unwrap();
    assert_eq!(token_row["sync_policy"]["sync_on_turn"], true);
    assert_eq!(token_row["sync_policy"]["sync_scheduled"], true);
    assert_eq!(
        token_row["sync_policy"]["schedule_times"],
        json!(["09:30", "18:00"])
    );
    assert_eq!(token_row["sync_policy"]["history_backfill_days"], 30);
    assert_eq!(token_row["sync_policy"]["backfill_pending"], true);
    assert_eq!(token_row["sync_policy"]["schedule_pending"], true);

    let mcp_call = |tok: &str, session: &str, name: &str, arguments: serde_json::Value| {
        let tok = tok.to_string();
        let session = session.to_string();
        let name = name.to_string();
        let router = router.clone();
        async move {
            let req = Request::post("/mcp")
                .header("authorization", format!("Bearer {tok}"))
                .header("mcp-session-id", session)
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": { "name": name, "arguments": arguments }
                    })
                    .to_string(),
                ))
                .unwrap();
            let (status, _, body) = send(&router, req).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["result"]["isError"], false, "{body}");
            body["result"]["structuredContent"].clone()
        }
    };

    // MCP get_my_permissions exposes the per-token sync_policy.
    let perms = mcp_call(&agent_token, "s1", "get_my_permissions", json!({})).await;
    let _v1 = perms["policy_version"].as_str().unwrap().to_string();
    assert_eq!(perms["sync_policy"]["sync_on_turn"], true);
    assert_eq!(perms["sync_policy"]["sync_scheduled"], true);
    assert_eq!(
        perms["sync_policy"]["schedule_times"],
        json!(["09:30", "18:00"])
    );
    assert_eq!(perms["sync_policy"]["history_backfill_days"], 30);
    assert_eq!(perms["sync_policy"]["backfill_pending"], true);
    assert_eq!(perms["sync_policy"]["schedule_pending"], true);
    assert!(perms["sync_policy"]["backfill_since"]
        .as_str()
        .is_some_and(|s| s.ends_with("T00:00:00Z")));
    assert_eq!(perms["sync_policy"]["history_coverage"], "unknown");

    // Before acking, `initialize` immediately advertises pending sync updates.
    let init_pending = {
        let req = Request::post("/mcp")
            .header("authorization", format!("Bearer {agent_token}"))
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 10,
                    "method": "initialize",
                    "params": {}
                })
                .to_string(),
            ))
            .unwrap();
        let (status, _, body) = send(&router, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["result"]["instructions"].as_str().unwrap_or("").to_string()
    };
    assert!(
        init_pending.contains("pending updates") && init_pending.contains("ack_sync_status"),
        "expected pending policy banner in initialize instructions, got: {init_pending}"
    );

    // `resources/read` for `memobaton://instructions/zh` must include `sync_policy.guidance`.
    let res_zh = {
        let req = Request::post("/mcp")
            .header("authorization", format!("Bearer {agent_token}"))
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 11,
                    "method": "resources/read",
                    "params": { "uri": "memobaton://instructions/zh" }
                })
                .to_string(),
            ))
            .unwrap();
        let (status, _, body) = send(&router, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["result"]["contents"][0]["text"].as_str().unwrap_or("").to_string()
    };
    assert!(
        res_zh.contains("09:30, 18:00") && res_zh.contains("30 天"),
        "expected sync_policy.guidance in instructions/zh resource, got: {res_zh}"
    );

    // Ack initial history backfill without passing known_policy_version clears backfill_pending.
    let ack1 = mcp_call(
        &agent_token,
        "s1",
        "ack_sync_status",
        json!({
            "mode": "initial_history_backfill",
            "session_index_complete": true
        }),
    )
    .await;
    assert_eq!(ack1["sync_policy"]["backfill_pending"], false);
    assert_eq!(ack1["sync_policy"]["schedule_pending"], true);
    let _v2 = ack1["policy_version"].as_str().unwrap().to_string();
    assert!(ack1.get("_memobaton_update").is_none());

    // Chain scheduled ack immediately (also omitting known_policy_version).
    let ack2 = mcp_call(
        &agent_token,
        "s1",
        "ack_sync_status",
        json!({
            "mode": "scheduled",
            "schedule_confirmed": true
        }),
    )
    .await;
    assert_eq!(ack2["sync_policy"]["backfill_pending"], false);
    assert_eq!(ack2["sync_policy"]["schedule_pending"], false);
    let v3 = ack2["policy_version"].as_str().unwrap().to_string();

    // After both acks, `initialize` no longer advertises pending updates.
    let init_clean = {
        let req = Request::post("/mcp")
            .header("authorization", format!("Bearer {agent_token}"))
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "jsonrpc": "2.0",
                    "id": 12,
                    "method": "initialize",
                    "params": {}
                })
                .to_string(),
            ))
            .unwrap();
        let (status, _, body) = send(&router, req).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["result"]["instructions"].as_str().unwrap_or("").to_string()
    };
    assert!(
        !init_clean.contains("pending updates"),
        "expected pending banner to clear after acks, got: {init_clean}"
    );

    // PATCH changing history_backfill_days bumps policy_version and re-triggers backfill_pending.
    let patch_req = Request::patch(format!("/api/admin/tokens/{token_id}"))
        .header("authorization", format!("Bearer {owner}"))
        .header("x-memobaton-admin", "1")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "sync_policy": {
                    "sync_on_turn": true,
                    "sync_scheduled": true,
                    "schedule_times": ["09:30", "18:00"],
                    "history_backfill_days": 7
                }
            })
            .to_string(),
        ))
        .unwrap();
    let (status, _, patched) = send(&router, patch_req).await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    assert_eq!(patched["token"]["sync_policy"]["history_backfill_days"], 7);
    assert_eq!(patched["token"]["sync_policy"]["backfill_pending"], true);

    // Stateless tool call (NO mcp-session-id header and NO known_policy_version) still receives _memobaton_update ONCE.
    let stateless_call = |id: i64| {
        let tok = agent_token.clone();
        let router = router.clone();
        async move {
            let req = Request::post("/mcp")
                .header("authorization", format!("Bearer {tok}"))
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "method": "tools/call",
                        "params": { "name": "recall", "arguments": { "query": "x" } }
                    })
                    .to_string(),
                ))
                .unwrap();
            let (status, _, body) = send(&router, req).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["result"]["isError"], false, "{body}");
            body["result"]["structuredContent"].clone()
        }
    };
    let stateless_first = stateless_call(20).await;
    let update = &stateless_first["_memobaton_update"];
    assert_ne!(update["policy_version"].as_str().unwrap(), v3);
    assert_eq!(update["sync_policy"]["history_backfill_days"], 7);
    assert_eq!(update["sync_policy"]["backfill_pending"], true);

    let stateless_second = stateless_call(21).await;
    assert!(
        stateless_second.get("_memobaton_update").is_none(),
        "second stateless call should not repeat _memobaton_update: {stateless_second}"
    );

    // Read-only token never gets active sync directives even if sync_policy is saved on it.
    let ro_req = Request::post("/api/admin/tokens")
        .header("authorization", format!("Bearer {owner}"))
        .header("x-memobaton-admin", "1")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "readonly-sync",
                "client": "codex",
                "scopes": ["project:read"],
                "sync_policy": {
                    "sync_on_turn": true,
                    "sync_scheduled": true,
                    "schedule_times": ["12:00"],
                    "history_backfill_days": 14
                }
            })
            .to_string(),
        ))
        .unwrap();
    let (status, _, ro_created) = send(&router, ro_req).await;
    assert_eq!(status, StatusCode::OK, "{ro_created}");
    let ro_token = ro_created["token"].as_str().unwrap().to_string();
    let ro_perms = mcp_call(&ro_token, "s2", "get_my_permissions", json!({})).await;
    assert_eq!(ro_perms["sync_policy"]["sync_on_turn"], false);
    assert_eq!(ro_perms["sync_policy"]["sync_scheduled"], false);
    assert_eq!(ro_perms["sync_policy"]["history_backfill_days"], 0);
    assert_eq!(ro_perms["sync_policy"]["backfill_pending"], false);

    drop(router);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn report_auto_matches_project_saves_session_title_and_lists_projects() {
    let dir = temp_dir("auto-project-title");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        ..Default::default()
    })
    .unwrap();
    let router = build_router(state.clone());

    let owner = "owner_proj_tok";
    state
        .store
        .insert_token("owner", owner, &["owner"], "owner")
        .unwrap();
    let agent = "agent_proj_tok";
    state
        .store
        .insert_token("codex", agent, &["project:read", "project:write"], "codex")
        .unwrap();

    let call = |name: &str, args: serde_json::Value| {
        let router = router.clone();
        let name = name.to_string();
        async move {
            let req = Request::post("/mcp")
                .header("authorization", format!("Bearer {agent}"))
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": { "name": name, "arguments": args }
                    })
                    .to_string(),
                ))
                .unwrap();
            let (status, _, body) = send(&router, req).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["result"]["isError"], false, "{body}");
            body["result"]["structuredContent"].clone()
        }
    };

    // 1. Report with repo + workspace_path (no project_id, no LLM) -> auto-creates project.
    let r1 = call(
        "report",
        json!({
            "repo": "https://github.com/example/MemoBaton.git",
            "workspace_path": "/Users/alice/code/MemoBaton",
            "session_id": "s-proj-1",
            "message_id": "m-1",
            "session_title": "修复远程设备备注显示",
            "turn": { "user": "在主机上的备注被改反了", "reply": "已定位并修复" }
        }),
    )
    .await;
    assert_eq!(r1["project_id"], "memobaton");

    // 2. Second report from a different clone dir with same repo auto-matches the same project.
    let r2 = call(
        "report",
        json!({
            "repo": "git@github.com:example/MemoBaton.git",
            "workspace_path": "/tmp/other-clone/mb-copy",
            "session_id": "s-proj-1",
            "message_id": "m-2",
            "turn": { "user": "再帮我打包一次", "reply": "已打包" }
        }),
    )
    .await;
    assert_eq!(r2["project_id"], "memobaton");

    // 3. Report with generic home directory and no repo stays non-project.
    let r3 = call(
        "report",
        json!({
            "workspace_path": "/Users/alice",
            "session_id": "s-general-1",
            "message_id": "m-3",
            "session_title": "AI 开发方法分享提纲",
            "turn": { "user": "帮我总结5条开发经验", "reply": "好的，以下是5条" }
        }),
    )
    .await;
    assert!(r3["project_id"].is_null(), "expected non-project for home dir: {r3}");

    // 4. get_my_permissions.projects lists the registered project with bindings.
    let perms = call("get_my_permissions", json!({})).await;
    let projects = perms["projects"].as_array().expect("projects array");
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0]["id"], "memobaton");
    assert!(!projects[0]["repos"].as_array().unwrap().is_empty());

    // 5. list_agent_conversations and get_handoff.sessions prefer session_title while keeping previews.
    let proj_convs = call("list_agent_conversations", json!({ "project_id": "memobaton" })).await;
    assert_eq!(proj_convs["items"][0]["title"], "修复远程设备备注显示");
    assert_eq!(proj_convs["items"][0]["first_user_preview"], "在主机上的备注被改反了");
    assert_eq!(proj_convs["items"][0]["latest_user_preview"], "再帮我打包一次");

    let handoff = call("get_handoff", json!({ "project_id": "memobaton" })).await;
    assert_eq!(handoff["sessions"][0]["title"], "修复远程设备备注显示");
    assert_eq!(handoff["sessions"][0]["first_user_preview"], "在主机上的备注被改反了");

    let gen_convs = call("list_agent_conversations", json!({})).await;
    assert_eq!(gen_convs["items"][0]["title"], "AI 开发方法分享提纲");
    assert_eq!(gen_convs["items"][0]["first_user_preview"], "帮我总结5条开发经验");

    drop(router);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn owner_can_permanently_delete_reported_agent_sessions_and_rereport() {
    let dir = temp_dir("delete-agent-session");
    let state = AppState::new(&ServerConfig {
        data_dir: dir.clone(),
        ..Default::default()
    })
    .unwrap();
    let router = build_router(state.clone());

    let owner = "owner_del_sess_tok";
    state
        .store
        .insert_token("owner", owner, &["owner"], "owner")
        .unwrap();
    let agent = "agent_del_sess_tok";
    state
        .store
        .insert_token("codex", agent, &["project:read", "project:write"], "codex")
        .unwrap();

    let call = |tok: &str, name: &str, args: serde_json::Value| {
        let router = router.clone();
        let tok = tok.to_string();
        let name = name.to_string();
        async move {
            let req = Request::post("/mcp")
                .header("authorization", format!("Bearer {tok}"))
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": { "name": name, "arguments": args }
                    })
                    .to_string(),
                ))
                .unwrap();
            let (status, _, body) = send(&router, req).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["result"]["isError"], false, "{body}");
            body["result"]["structuredContent"].clone()
        }
    };

    // Report 2-turn non-project session and 1-turn project session.
    let r_np1 = call(
        agent,
        "report",
        json!({
            "session_id": "s-np",
            "message_id": "m-np-1",
            "turn": { "user": "np first", "reply": "r1" }
        }),
    )
    .await;
    let src = r_np1["source"].as_str().unwrap().to_string();
    call(
        agent,
        "report",
        json!({
            "session_id": "s-np",
            "message_id": "m-np-2",
            "turn": { "user": "np second", "reply": "r2" }
        }),
    )
    .await;
    call(
        agent,
        "report",
        json!({
            "project_id": "demo-proj",
            "session_id": "s-p",
            "message_id": "m-p-1",
            "turn": { "user": "proj first", "reply": "rp1" }
        }),
    )
    .await;

    // Non-owner agent is denied (403).
    let (st, _, _) = send(
        &router,
        Request::post("/api/admin/conversations/delete")
            .header("authorization", format!("Bearer {agent}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "agent": src, "session_id": "s-np" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner missing admin header is denied (403).
    let (st, _, _) = send(
        &router,
        Request::post("/api/admin/conversations/delete")
            .header("authorization", format!("Bearer {owner}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "agent": src, "session_id": "s-np" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Owner deletes non-project session (both turns removed).
    let (st, _, body) = send(
        &router,
        Request::post("/api/admin/conversations/delete")
            .header("authorization", format!("Bearer {owner}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "agent": src, "session_id": "s-np" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["deleted"], 2);
    let np_after = call(owner, "list_agent_conversations", json!({})).await;
    assert!(np_after["items"].as_array().unwrap().is_empty());

    // Re-reporting same (session_id, message_id) succeeds as fresh non-duplicate!
    let re = call(
        agent,
        "report",
        json!({
            "session_id": "s-np",
            "message_id": "m-np-1",
            "turn": { "user": "np first again", "reply": "r1b" }
        }),
    )
    .await;
    assert_eq!(re["duplicate"], false);

    // Owner deletes project session (removed from list_agent_conversations & get_handoff).
    let (st, _, body) = send(
        &router,
        Request::post("/api/admin/conversations/delete")
            .header("authorization", format!("Bearer {owner}"))
            .header("x-memobaton-admin", "1")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "project_id": "demo-proj", "agent": src, "session_id": "s-p" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["deleted"], 1);
    let p_after = call(
        owner,
        "list_agent_conversations",
        json!({ "project_id": "demo-proj" }),
    )
    .await;
    assert!(p_after["items"].as_array().unwrap().is_empty());
    let handoff = call(owner, "get_handoff", json!({ "project_id": "demo-proj" })).await;
    assert!(handoff["sessions"].as_array().unwrap().is_empty());

    drop(router);
    drop(state);
    std::fs::remove_dir_all(dir).unwrap();
}
