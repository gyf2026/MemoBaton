use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use memobaton_core::store::{generate_uuid_v4, KV_REQUIRE_TOKEN};
use memobaton_server::{api::build_router, AppState, ServerConfig};
use tower::ServiceExt;
fn config() -> ServerConfig {
    ServerConfig {
        data_dir: std::env::temp_dir().join(generate_uuid_v4()),
        ..Default::default()
    }
}
#[tokio::test]
async fn external_auth_stays_required_and_malformed_setting_fails_closed() {
    let cfg = config();
    let local = AppState::new(&cfg).unwrap();
    local.store.set_kv(KV_REQUIRE_TOKEN, "broken").unwrap();
    assert!(local.effective_require_token());
    local.store.set_kv(KV_REQUIRE_TOKEN, "true").unwrap();
    local
        .store
        .insert_token_ex("owner", "test", &["owner"], "test", "test", "")
        .unwrap();
    local.plugins.stop_all_workers();
    drop(local);
    let state = AppState::new(&ServerConfig {
        host: "0.0.0.0".into(),
        ..cfg
    })
    .unwrap();
    let router = build_router(state.clone());
    let res = router
        .oneshot(
            Request::post("/api/admin/access/require_token")
                .header("authorization", "Bearer test")
                .header("x-memophin-admin", "1")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"require_token":false}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    state.store.set_kv(KV_REQUIRE_TOKEN, "false").unwrap();
    assert!(state.effective_require_token());
    state.plugins.stop_all_workers();
}
#[tokio::test]
async fn local_browser_boundary() {
    let state = AppState::new(&config()).unwrap();
    let router = build_router(state.clone());
    for (host, origin, expected) in [
        ("localhost:8766", "http://localhost:8766", 200),
        ("localhost:8766", "https://other.invalid", 403),
        ("localhost:8766", "null", 403),
        ("other.invalid", "http://other.invalid", 403),
        ("localhost:8766", "http://localhost:8767", 403),
    ] {
        let res = router
            .clone()
            .oneshot(
                Request::get("/api/admin/settings")
                    .header("host", host)
                    .header("origin", origin)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), expected, "{host} {origin}");
        assert!(!res.headers().contains_key("access-control-allow-origin"));
    }
    state.plugins.stop_all_workers();
}
#[tokio::test]
async fn phone_upload_bound_to_instance() {
    let state = AppState::new(&ServerConfig {
        require_token: true,
        ..config()
    })
    .unwrap();
    state
        .store
        .insert_token_ex("phone", "test", &["transcript:write"], "phone", "test", "")
        .unwrap();
    let router = build_router(state.clone());
    let info = router
        .clone()
        .oneshot(Request::get("/api/instance").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let body = axum::body::to_bytes(info.into_body(), 1024).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({"instance_id":state.instance_id})
    );
    for (instance, expected) in [
        (None, 409),
        (Some("different"), 409),
        (Some(&state.instance_id[..]), 204),
        (Some(&state.instance_id[..]), 204),
    ] {
        let mut req = Request::post("/api/recordings?client=phone")
            .header("authorization", "Bearer test")
            .header("recording-id", "0123456789abcdef01234567")
            .header("recorded-at-ms", "1735689600000");
        if let Some(id) = instance {
            req = req.header("x-memophin-instance-id", id);
        }
        let res = router
            .clone()
            .oneshot(req.body(Body::from(vec![0u8; 32000])).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), expected);
    }
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn memory_only_no_placeholder_or_loaded_asr() {
    let cfg = config();
    for _ in 0..2 {
        let state = AppState::new(&cfg).unwrap();
        for plugin in ["capture_http", "transcription"] {
            state.plugins.disable(plugin).unwrap();
        }
        let report = state.plugins.report();
        for plugin in ["insights", "capture_http", "transcription"] {
            assert_eq!(report.components[plugin].running_workers, 0);
            assert!(!report.components[plugin].loaded);
        }
        assert!(state.plugins.is_enabled("mcp_http") && state.plugins.is_enabled("skill_api"));
        assert!(!state.is_llm_configured());
        state.plugins.stop_all_workers();
    }
}
