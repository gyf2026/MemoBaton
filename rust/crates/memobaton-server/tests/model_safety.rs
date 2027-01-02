use axum::{
    body::Body,
    http::{Request, StatusCode},
    routing::post,
    Router,
};
use chrono::Utc;
use memobaton_core::{
    llm::{save_llm_config, LlmConfig, LlmProvider, MockLlmProvider, OpenAiCompatLlmProvider},
    store::{generate_uuid_v4, Store, KV_LLM_CONFIG},
};
use memobaton_server::{api::build_router, AppState, ServerConfig};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tower::ServiceExt;

fn opt_in_voice_organization(store:&Store) {
    let mut settings=memobaton_core::guided::load_guided_settings(store);
    settings.auto_organize=true;
    memobaton_core::guided::save_guided_settings(store,&settings).unwrap();
}

fn config() -> ServerConfig {
    ServerConfig {
        data_dir: std::env::temp_dir().join(format!("model-safety-{}", generate_uuid_v4())),
        organize_settle_secs: 0,
        require_token: true,
        llm_env_override: Some(LlmConfig {
            provider: "openai".into(),
            model: "synthetic".into(),
            base_url: "https://example.invalid/v1".into(),
            api_key: "fake-model-secret".into(),
            consent: false,
        }),
        ..Default::default()
    }
}

async fn request(router: &Router, path: &str, body: Value) -> StatusCode {
    let req = Request::post(path)
        .header("authorization", "Bearer test-owner")
        .header("x-memophin-admin", "1")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    router.clone().oneshot(req).await.unwrap().status()
}

async fn mock(redirect: Option<String>) -> (String, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || async move {
            use axum::response::IntoResponse;
            seen.fetch_add(1, Ordering::SeqCst);
            if let Some(url) = redirect {
                axum::response::Redirect::temporary(&url).into_response()
            } else {
                axum::Json(json!({"choices":[{"message":{"content":"OK"}}]})).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, count)
}

#[tokio::test]
async fn reject_unconsented_env_including_provider_default() {
    let cfg = config();
    let state = AppState::new(&cfg).unwrap();
    assert!(!state.is_llm_configured());
    assert!(state.organizer.resolve_provider().is_err());
    let mut remote = cfg.llm_env_override.unwrap();
    remote.base_url.clear();
    assert!(OpenAiCompatLlmProvider::from_config(&remote).is_err());
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn disabled_or_malformed_never_falls_back_to_valid_environment() {
    let (url, count) = mock(None).await;
    let mut cfg = config();
    cfg.llm_env_override.as_mut().unwrap().base_url = url.clone();
    let state = AppState::new(&cfg).unwrap();
    state
        .store
        .insert_token("test-owner", "test-owner", &["owner"], "console")
        .unwrap();
    let router = build_router(state.clone());
    assert!(state.is_llm_configured());
    assert_eq!(
        request(&router, "/api/admin/llm/test", json!({})).await,
        StatusCode::OK
    );
    let provider = state.organizer.resolve_provider().unwrap();
    assert_eq!(
        request(&router, "/api/admin/llm/disable", json!({})).await,
        StatusCode::OK
    );
    assert!(!state.is_llm_configured());
    assert!(!state.organizer.is_worker_running());
    assert!(provider.chat(&[], None, None).await.is_err());
    state.plugins.stop_all_workers();
    drop(router);
    drop(state);
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());
    for value in [None, Some("{bad")] {
        if let Some(s) = value {
            state.store.set_kv(KV_LLM_CONFIG, s).unwrap();
        }
        assert!(!state.is_llm_configured());
        assert!(state.organizer.resolve_provider().is_err());
        assert!(request(&router, "/api/admin/llm/test", json!({}))
            .await
            .is_client_error());
        assert!(
            request(&router, "/api/admin/ask", json!({"question":"synthetic"}))
                .await
                .is_client_error()
        );
        assert!(!state.organizer.organize_now("manual").await.ok);
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn no_redirect_of_prompt_or_key() {
    let (sink, hits) = mock(None).await;
    let (source, first) = mock(Some(format!("{sink}/v1/chat/completions"))).await;
    let mut cfg = config().llm_env_override.unwrap();
    cfg.base_url = source;
    let provider = OpenAiCompatLlmProvider::from_config(&cfg).unwrap();
    assert!(provider.chat(&[], None, None).await.is_err());
    assert_eq!(first.load(Ordering::SeqCst), 1);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn saved_secret_survives_restart_outside_sqlite() {
    let cfg = config();
    let mut model = cfg.llm_env_override.clone().unwrap();
    model.base_url = "http://127.0.0.1:10001".into();
    {
        let store = Store::open(&cfg.data_dir, false).unwrap();
        save_llm_config(&store, Some(&model)).unwrap();
        assert!(!store
            .get_kv(KV_LLM_CONFIG)
            .unwrap()
            .unwrap()
            .contains(&model.api_key));
        assert!(!format!("{model:?}").contains(&model.api_key));
    }
    let state = AppState::new(&cfg).unwrap();
    assert_eq!(state.effective_llm_config().as_ref(), Some(&model));
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn recover_backlog_without_new_audio() {
    let cfg = config();
    {
        let store = Store::open(&cfg.data_dir, false).unwrap();
        let now = Utc::now();
        store
            .insert_segment("synthetic", "device", now, now, Some("zh"), "合成转写")
            .unwrap();
    }
    let state = AppState::new(&cfg).unwrap();
    opt_in_voice_organization(&state.store);
    state
        .organizer
        .set_provider_override(Some(Arc::new(MockLlmProvider::with_fn("mock", |_| {
            Ok(r#"[{"text":"合成摘要"}]"#.into())
        }))));
    tokio::time::timeout(Duration::from_secs(1), async {
        while state.organizer.pending_count() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("backlog stranded");
    assert_eq!(state.organizer.status().items.len(), 1);
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn legacy_key_migrates_only_after_verified_write_and_is_removed_on_disable() {
    let mut cfg = config();
    cfg.llm_env_override.as_mut().unwrap().consent = true;
    let legacy=json!({"provider":"ollama","model":"synthetic","api_key":"synthetic-legacy-credential","base_url":"http://127.0.0.1:23456"}).to_string();
    let secrets = cfg.data_dir.join(".secrets");
    {
        let store = Store::open(&cfg.data_dir, false).unwrap();
        store.set_kv(KV_LLM_CONFIG, &legacy).unwrap();
        std::fs::write(&secrets, "obstruction").unwrap();
        assert!(memobaton_core::llm::migrate_llm_secret(&store).is_err());
        assert_eq!(store.get_kv(KV_LLM_CONFIG).unwrap().unwrap(), legacy);
        std::fs::remove_file(&secrets).unwrap();
    }
    let state = AppState::new(&cfg).unwrap();
    let model = state.effective_llm_config().unwrap();
    assert!(model.api_key == "synthetic-legacy-credential");
    let raw = state.store.get_kv(KV_LLM_CONFIG).unwrap().unwrap();
    assert!(!raw.contains("api_key"));
    let key_path = std::fs::read_dir(&secrets)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            secrets.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            key_path.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    for file in ["memophin.sqlite3", "memophin.sqlite3-wal"] {
        let data = std::fs::read(cfg.data_dir.join(file)).unwrap_or_default();
        assert!(
            !data
                .windows(model.api_key.len())
                .any(|s| s == model.api_key.as_bytes()),
            "leftover credential in {file}"
        );
    }
    let mut changed: Value = serde_json::from_str(&raw).unwrap();
    changed["base_url"] = json!("http://127.0.0.1:23457");
    state
        .store
        .set_kv(KV_LLM_CONFIG, &changed.to_string())
        .unwrap();
    assert!(state.effective_llm_config().is_none());
    state.store.set_kv(KV_LLM_CONFIG, &raw).unwrap();
    let router = build_router(state.clone());
    state
        .store
        .insert_token("test-owner", "test-owner", &["owner"], "console")
        .unwrap();
    assert_eq!(
        request(&router, "/api/admin/llm/disable", json!({})).await,
        StatusCode::OK
    );
    assert!(!key_path.exists());
    assert!(!state.is_llm_configured());
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn configuration_change_wakes_backlog_and_retries_with_backoff() {
    let cfg = config();
    let state = AppState::new(&cfg).unwrap();
    let now = Utc::now();
    state
        .store
        .insert_segment("synthetic", "device", now, now, None, "synthetic")
        .unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(body): axum::Json<Value>| async move {
            let sys = body["messages"][0]["content"].as_str().unwrap_or("");
            if sys.contains("Stage A") {
                return (
                    StatusCode::OK,
                    axum::Json(json!({"choices":[{"message":{"content":"{\"paragraphs\":[]}"}}]})),
                );
            }
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                // First attempt returns a transient provider error so the worker waits for backoff.
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    axum::Json(json!({"error":"temporary outage"})),
                )
            } else {
                (
                    StatusCode::OK,
                    axum::Json(json!({"choices":[{"message":{"content":r#"[{"text":"synthetic summary"}]"#}}]})),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let router = build_router(state.clone());
    state
        .store
        .insert_token("test-owner", "test-owner", &["owner"], "console")
        .unwrap();
    assert!(!state.organizer.is_worker_running());
    assert_eq!(
        request(
            &router,
            "/api/admin/llm",
            json!({"provider":"openai","model":"synthetic","base_url":url})
        )
        .await,
        StatusCode::OK
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while hits.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(state.organizer.pending_count(), 1);
    tokio::time::timeout(Duration::from_secs(4), async {
        while state.organizer.pending_count() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert_eq!(state.store.counts().unwrap().memories, 1);
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn worker_status_tracks_disable_pause_and_reenable() {
    let state = AppState::new(&config()).unwrap();
    opt_in_voice_organization(&state.store);
    let router = build_router(state.clone());
    state
        .store
        .insert_token("test-owner", "test-owner", &["owner"], "console")
        .unwrap();
    let (url, _) = mock(None).await;
    let cfg = json!({"provider":"openai","base_url":url,"model":"mock"});
    let task = "memory-organize".to_string();
    for _ in 0..2 {
        assert_eq!(
            request(&router, "/api/admin/llm", cfg.clone()).await,
            StatusCode::OK
        );
        assert!(state.organizer.is_worker_running());
        assert!(state
            .plugins
            .low_power_status()
            .background_tasks
            .contains(&task));
        let low = state.plugins.set_low_power(true).unwrap();
        assert!(!low.background_tasks.contains(&task));
        assert!(low.paused_tasks.contains(&task));
        assert_eq!(
            request(&router, "/api/admin/llm/disable", json!({})).await,
            StatusCode::OK
        );
        assert!(!state.organizer.is_worker_running());
        assert!(!state
            .plugins
            .low_power_status()
            .paused_tasks
            .contains(&task));
        assert!(!state
            .plugins
            .set_low_power(false)
            .unwrap()
            .background_tasks
            .contains(&task));
    }
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn corrupt_watermarks_block_replay_and_commit_without_losing_original() {
    use memobaton_core::store::{DraftMemory, KV_ORGANIZER_WATERMARKS};
    let cfg = config();
    let now = Utc::now();
    let segment_id = {
        let store = Store::open(&cfg.data_dir, false).unwrap();
        store.set_kv(KV_ORGANIZER_WATERMARKS, "{bad").unwrap();
        store
            .insert_segment("synthetic", "device", now, now, None, "synthetic")
            .unwrap()
    };
    let state = AppState::new(&cfg).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    state
        .organizer
        .set_provider_override(Some(Arc::new(MockLlmProvider::with_fn(
            "synthetic",
            move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
                Ok(r#"[{"text":"synthetic"}]"#.into())
            },
        ))));
    tokio::task::yield_now().await;
    let router = build_router(state.clone());
    state
        .store
        .insert_token("test-owner", "test-owner", &["owner"], "console")
        .unwrap();
    let draft = DraftMemory {
        kind: "summary".into(),
        text: "synthetic".into(),
        title: None,
        details: None,
    };
    for damaged in ["{bad", r#"{"1":-1}"#, r#"{"unknown":1}"#] {
        if damaged != "{bad" {
            state
                .store
                .set_kv(KV_ORGANIZER_WATERMARKS, damaged)
                .unwrap();
        }
        let result = state.organizer.organize_now("manual").await;
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert!(!result.ok);
        assert!(result.error.unwrap().contains("水位"));
        assert_eq!(
            request(&router, "/api/admin/organize", json!({"async":true})).await,
            StatusCode::CONFLICT
        );
        assert!(state
            .store
            .commit_organized_batch(1, segment_id, std::slice::from_ref(&draft), None, None, now)
            .is_err());
        assert_eq!(
            state
                .store
                .get_kv(KV_ORGANIZER_WATERMARKS)
                .unwrap()
                .as_deref(),
            Some(damaged)
        );
        assert_eq!(state.store.counts().unwrap().memories, 0);
    }
    state.store.set_kv(KV_ORGANIZER_WATERMARKS, "{}").unwrap();
    assert!(state.organizer.organize_now("manual").await.ok);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(state.store.counts().unwrap().memories, 1);
    state.plugins.stop_all_workers();
}

async fn get_json(router: &Router, path: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::get(path);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = router
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, val)
}

#[tokio::test]
async fn task6_get_admin_llm_reports_effective_state_without_secrets() {
    let mut cfg = config();
    cfg.llm_env_override.as_mut().unwrap().base_url = "http://127.0.0.1:11434".into();
    let state = AppState::new(&cfg).unwrap();
    state
        .store
        .insert_token("test-owner", "test-owner", &["owner"], "console")
        .unwrap();
    let router = build_router(state.clone());

    // Env state
    let (status, env_view) = get_json(&router, "/api/admin/llm", Some("test-owner")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(env_view["state"], "env");
    assert_eq!(env_view["configured"], true);
    assert_eq!(env_view["enabled"], true);
    assert_eq!(env_view["is_local"], true);
    assert_eq!(env_view["requires_consent"], false);
    assert_eq!(env_view["has_api_key"], true);
    assert!(!env_view.to_string().contains("fake-model-secret"));
    assert_eq!(env_view["used_by"], json!(["organize", "project_summary", "ask"]));

    // Settings snapshot also includes llm
    let (s_status, settings) = get_json(&router, "/api/admin/settings", Some("test-owner")).await;
    assert_eq!(s_status, StatusCode::OK);
    assert_eq!(settings["llm"]["state"], "env");
    assert!(!settings.to_string().contains("fake-model-secret"));

    // Explicit disable MUST return disabled even when env var is set
    assert_eq!(
        request(&router, "/api/admin/llm/disable", json!({})).await,
        StatusCode::OK
    );
    let (status, dis_view) = get_json(&router, "/api/admin/llm", Some("test-owner")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(dis_view["state"], "disabled");
    assert_eq!(dis_view["configured"], false);
    assert_eq!(dis_view["enabled"], false);
    assert_eq!(dis_view["used_by"], json!([]));

    // Saved remote config with consent
    assert_eq!(
        request(
            &router,
            "/api/admin/llm",
            json!({
                "provider": "openai",
                "model": "gpt-4o-mini",
                "base_url": "https://api.openai.com/v1",
                "api_key": "sk-never-leak",
                "consent": true
            })
        )
        .await,
        StatusCode::OK
    );
    let (status, saved_view) = get_json(&router, "/api/admin/llm", Some("test-owner")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(saved_view["state"], "saved");
    assert_eq!(saved_view["configured"], true);
    assert_eq!(saved_view["enabled"], true);
    assert_eq!(saved_view["is_local"], false);
    assert_eq!(saved_view["requires_consent"], true);
    assert_eq!(saved_view["consent"], true);
    assert_eq!(saved_view["has_api_key"], true);
    assert!(!saved_view.to_string().contains("sk-never-leak"));

    // Corrupt state returns 200 with state=corrupt and error message instead of 500
    state.store.set_kv(KV_LLM_CONFIG, "{broken").unwrap();
    let (status, corrupt_view) = get_json(&router, "/api/admin/llm", Some("test-owner")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(corrupt_view["state"], "corrupt");
    assert_eq!(corrupt_view["configured"], false);
    assert_eq!(corrupt_view["enabled"], false);
    assert!(corrupt_view["error"].as_str().is_some_and(|s| !s.is_empty()));

    // Unauthenticated request rejected
    let (status, _) = get_json(&router, "/api/admin/llm", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    state.plugins.stop_all_workers();
}

async fn admin_json(router: &Router, method: &str, path: &str, body: Value, token: &str) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("x-memobaton-admin", "1")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string())).unwrap();
    let response = router.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn model_list_is_owner_only_and_bound_to_the_supplied_endpoint() {
    use axum::{http::HeaderMap, routing::get};
    let state = AppState::new(&config()).unwrap();
    state.store.insert_token("owner", "test-owner", &["owner"], "console").unwrap();
    state.store.insert_token("reader", "reader", &["memory:read"], "console").unwrap();
    let router = build_router(state.clone());
    let list = "/api/admin/llm/models";
    let mock = Router::new()
        .route("/v1/models", get(|headers: HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer synthetic-key");
            axum::Json(json!({"data":[{"id":"z"},{"id":"a"},{"id":"z"},{"id":"synthetic-key"},{"id":""}]}))
        }))
        .route("/other/v1/models", get(|headers: HeaderMap| async move {
            assert!(!headers.contains_key("authorization"));
            axum::Json(json!({"data":[{"id":"other"}]}))
        }))
        .route("/failed/v1/models", get(|| async { (StatusCode::UNAUTHORIZED, "sensitive details") }))
        .route("/redirect/v1/models", get(|| async { axum::response::Redirect::temporary("/v1/models") }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let draft = json!({"provider":"custom","base_url":base,"api_key":"synthetic-key"});
    for (path, body) in [(list, draft.clone()), ("/api/admin/rules/check", json!({"official":{}}))] {
        assert_eq!(admin_json(&router,"POST",path,body.clone(),"reader").await.0,StatusCode::FORBIDDEN);
        assert_eq!(admin_json(&router,"POST",path,body,"invalid").await.0,StatusCode::UNAUTHORIZED);
    }
    assert_eq!(request(&router,list,json!({"provider":"openai"})).await,StatusCode::BAD_REQUEST);
    let expected = (StatusCode::OK,json!({"models":["a","z"]}));
    assert_eq!(admin_json(&router,"POST",list,draft.clone(),"test-owner").await,expected);
    assert!(state.effective_llm_config().is_none());
    let mut saved = draft;
    saved["model"] = json!("z");
    assert_eq!(request(&router,"/api/admin/llm",saved).await,StatusCode::OK);
    let lookup = |url: String| json!({"provider":"custom","base_url":url});
    assert_eq!(admin_json(&router,"POST",list,lookup(base.clone()),"test-owner").await,expected);
    assert_eq!(admin_json(&router,"POST",list,lookup(format!("{base}/other")),"test-owner").await,
               (StatusCode::OK,json!({"models":["other"]})));
    for suffix in ["failed","redirect","missing"] {
        let (status, error) = admin_json(&router,"POST",list,lookup(format!("{base}/{suffix}")),"test-owner").await;
        assert_eq!(status,StatusCode::BAD_GATEWAY);
        assert!(!error.to_string().contains("sensitive details"));
    }
    assert_eq!(state.effective_llm_config().unwrap().model,"z");
    assert_eq!(request(&router,"/api/admin/llm/disable",json!({})).await,StatusCode::OK);
    assert_eq!(request(&router,list,lookup(base)).await,StatusCode::BAD_REQUEST);
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn new_automatic_preference_is_gated_and_explicit_off_survives_prepare_and_restart() {
    let cfg = config();
    let state = AppState::new(&cfg).unwrap();
    state.store.insert_token("owner", "test-owner", &["owner"], "console").unwrap();
    let router = build_router(state.clone());
    let path = "/api/admin/guided-settings";
    let (_,mut settings) = get_json(&router,path,Some("test-owner")).await;
    assert_eq!(settings["auto_organize"],true);
    assert!(!state.organizer.is_worker_running());
    state.store.set_kv(memobaton_core::guided::KV_GUIDED_SETTINGS, "{bad").unwrap();
    assert_eq!(get_json(&router,path,Some("test-owner")).await.1["auto_organize"],false);
    settings["auto_organize"] = json!(false);
    assert_eq!(admin_json(&router,"PUT",path,settings.clone(),"test-owner").await,(StatusCode::OK,settings.clone()));
    let (url,hits) = mock(None).await;
    let now = Utc::now();
    state.store.insert_segment("synthetic","device",now,now,None,"fixture").unwrap();
    assert_eq!(request(&router,"/api/admin/llm",json!({"provider":"custom","base_url":url,"model":"m"})).await,StatusCode::OK);
    let (status, prepared) = admin_json(&router,"POST","/api/admin/features/prepare",json!({"feature":"organize"}),"test-owner").await;
    assert_eq!(status,StatusCode::OK);
    assert_eq!(prepared["auto_organize"],false);
    assert!(!state.organizer.is_worker_running());
    state.plugins.stop_all_workers();
    drop(router);
    drop(state);
    let state = AppState::new(&cfg).unwrap();
    let router = build_router(state.clone());
    assert_eq!(get_json(&router,path,Some("test-owner")).await.1,settings);
    assert!(!state.organizer.is_worker_running());
    assert_eq!(hits.load(Ordering::SeqCst),0);
    settings["auto_organize"] = json!(true);
    assert_eq!(admin_json(&router,"PUT",path,settings.clone(),"test-owner").await,(StatusCode::OK,settings));
    assert!(state.organizer.is_worker_running());
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn cloud_speech_requires_owner_consent_and_never_follows_redirects() {
    use axum::{response::Redirect, routing::get};
    let state = AppState::new(&config()).unwrap();
    state.store.insert_token("owner", "test-owner", &["owner"], "console").unwrap();
    state.store.insert_token("reader", "reader", &["memory:read"], "console").unwrap();
    let router = build_router(state.clone());
    let sink = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = format!("http://{}/unexpected", sink.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let receiver = Router::new().fallback(move || async move {
        seen.fetch_add(1, Ordering::SeqCst);
        StatusCode::BAD_REQUEST
    });
    tokio::spawn(async move { axum::serve(sink, receiver).await.unwrap() });
    let redirect = move || async move { Redirect::temporary(&other) };
    let provider = Router::new()
        .route("/models", get(redirect.clone()))
        .route("/audio/transcriptions", post(redirect));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
    for action in ["models", "test"] {
        let path = format!("/api/admin/cloud-speech/{action}");
        let mut draft = json!({"base_url":base,"api_key":"test-secret","model":"abc","cloud_consent":true});
        for (token, status) in [("invalid", StatusCode::UNAUTHORIZED), ("reader", StatusCode::FORBIDDEN)] {
            assert_eq!(admin_json(&router, "POST", &path, draft.clone(), token).await.0, status);
        }
        let req = Request::post(&path)
            .header("authorization", "Bearer test-owner")
            .header("content-type", "application/json")
            .body(Body::from(draft.to_string())).unwrap();
        assert_eq!(router.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(request(&router, &path, draft.clone()).await, StatusCode::BAD_GATEWAY);
        draft["cloud_consent"] = json!(false);
        assert_eq!(request(&router, &path, draft).await, StatusCode::FORBIDDEN);
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    state.plugins.stop_all_workers();
}

#[tokio::test]
async fn backup_model_persists_outside_sqlite_disables_independently_and_tests_slot_only() {
    use axum::http::header;
    use memobaton_core::store::KV_LLM_BACKUP_CONFIG;

    let backup_auth = Arc::new(std::sync::Mutex::new(String::new()));
    let ba = Arc::clone(&backup_auth);
    let backup_hits = Arc::new(AtomicUsize::new(0));
    let bh = Arc::clone(&backup_hits);
    let mock_backup = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: axum::http::HeaderMap| {
            let ba = Arc::clone(&ba);
            let bh = Arc::clone(&bh);
            async move {
                bh.fetch_add(1, Ordering::SeqCst);
                *ba.lock().unwrap() = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                axum::Json(json!({
                    "model": "backup-model",
                    "choices": [{ "message": { "content": "BACKUP_OK" } }]
                }))
            }
        }),
    );
    let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_b = format!("http://{}/v1", listener_b.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener_b, mock_backup).await.unwrap() });

    let cfg = config();
    let state = AppState::new(&cfg).unwrap();
    state
        .store
        .insert_token("test-owner", "test-owner", &["owner"], "console")
        .unwrap();
    let router = build_router(state.clone());

    // Save primary (pointing to unreachable port) and backup (pointing to live mock).
    assert_eq!(
        request(
            &router,
            "/api/admin/llm",
            json!({
                "provider": "ollama",
                "model": "primary-model",
                "base_url": "http://127.0.0.1:1/v1",
                "api_key": "sk-primary-secret",
                "consent": false
            })
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        request(
            &router,
            "/api/admin/llm",
            json!({
                "slot": "backup",
                "provider": "custom",
                "model": "backup-model",
                "base_url": base_b,
                "api_key": "sk-backup-secret",
                "consent": false
            })
        )
        .await,
        StatusCode::OK
    );

    // SQLite must never contain plaintext backup key.
    let raw_backup_kv = state.store.get_kv(KV_LLM_BACKUP_CONFIG).unwrap().unwrap();
    assert!(!raw_backup_kv.contains("sk-backup-secret"));
    assert!(raw_backup_kv.contains("secret_id"));

    // Status exposes backup sanitized fields without secrets.
    let (st, view) = get_json(&router, "/api/admin/llm", Some("test-owner")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(view["model"], "primary-model");
    assert_eq!(view["backup"]["state"], "saved");
    assert_eq!(view["backup"]["model"], "backup-model");
    assert_eq!(view["backup"]["has_api_key"], true);
    assert!(!view.to_string().contains("sk-backup-secret"));
    assert!(!view.to_string().contains("sk-primary-secret"));

    // Testing primary slot MUST NOT fail over to backup!
    assert_eq!(
        request(&router, "/api/admin/llm/test", json!({})).await,
        StatusCode::BAD_GATEWAY
    );
    assert_eq!(backup_hits.load(Ordering::SeqCst), 0);

    // Testing backup slot with empty api_key reuses saved backup key directly!
    let (test_st, test_body) = admin_json(
        &router,
        "POST",
        "/api/admin/llm/test",
        json!({ "slot": "backup" }),
        "test-owner",
    )
    .await;
    assert_eq!(test_st, StatusCode::OK);
    assert_eq!(test_body["reply"], "BACKUP_OK");
    assert_eq!(backup_auth.lock().unwrap().as_str(), "Bearer sk-backup-secret");

    // Reopen store/AppState (restart) -> backup config & secret remain usable.
    state.plugins.stop_all_workers();
    drop(router);
    drop(state);
    let restarted = AppState::new(&cfg).unwrap();
    let restarted_router = build_router(restarted.clone());
    let (st2, view2) = get_json(&restarted_router, "/api/admin/llm", Some("test-owner")).await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(view2["backup"]["state"], "saved");
    assert_eq!(view2["backup"]["has_api_key"], true);

    // Disabling backup leaves primary intact.
    assert_eq!(
        request(
            &restarted_router,
            "/api/admin/llm/disable",
            json!({ "slot": "backup" })
        )
        .await,
        StatusCode::OK
    );
    let (_, view3) = get_json(&restarted_router, "/api/admin/llm", Some("test-owner")).await;
    assert_eq!(view3["state"], "saved");
    assert_eq!(view3["model"], "primary-model");
    assert_eq!(view3["backup"]["state"], "disabled");

    restarted.plugins.stop_all_workers();
}
