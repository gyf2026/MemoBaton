//! Stage 1C & Stage 2 integration tests: V5 (Agent endpoint selection), V8 (sync before organize),
//! and V9 (ask-before-run, in-progress skip, offline fallback, split-brain convergence).

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use memobaton_core::center_organize::{self, compute_batch_key};
use memobaton_core::store::mint_token;
use memobaton_server::api::centers::{check_before_organize, finish_organize_batch, OrganizeCoordDecision};
use memobaton_server::{api::build_router, AppState, ServerConfig};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;
use tower::ServiceExt;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(label: &str) -> PathBuf {
    let mut b = [0u8; 6];
    SystemRandom::new().fill(&mut b).unwrap();
    let d = std::env::temp_dir().join(format!(
        "memobaton-c2-{label}-{}-{}",
        std::process::id(),
        hex::encode(b)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn spawn_hub(dir: PathBuf) -> (Arc<AppState>, Router, String) {
    let cfg = ServerConfig {
        data_dir: dir,
        host: "127.0.0.1".into(),
        port: 0,
        require_token: true,
        advertised_urls: vec!["https://public.example.com".into()],
        ..Default::default()
    };
    let st = AppState::new(&cfg).unwrap();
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
async fn stage_1c_and_2_v5_v8_v9() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("s2");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));
    let (url_a, task_a) = bind_app(app_a.clone()).await;

    let (_, inv) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/invites")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "base_url": url_a, "display_name": "AlwaysOn A" }).to_string()))
            .unwrap(),
    )
    .await;
    let inv_url = inv["url"].as_str().unwrap();
    let (st, _) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": inv_url, "display_name": "Laptop B" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    // --- V5: connection options exposes local + peer non-loopback endpoints (never peer loopback!) ---
    let (st, opts) = run_json(
        &app_b,
        Request::builder()
            .uri("/api/admin/connections/options")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let centers = opts["group_centers"].as_array().unwrap();
    assert_eq!(centers.len(), 2);
    let peer = centers.iter().find(|c| c["is_local"] == false).unwrap();
    let peer_addrs = peer["addresses"].as_array().unwrap();
    assert!(
        peer_addrs.iter().all(|a| a["kind"] != "loopback"),
        "peer loopback must NEVER be offered in Agent setup"
    );
    assert!(peer_addrs.iter().any(|a| a["url"] == "https://public.example.com" && a["kind"] == "public_https"));

    // Verify private Tailscale (.ts.net not in public_urls) vs Funnel (.ts.net in public_urls).
    let peer_mid = peer["member_id"].as_str().unwrap();
    state_b
        .store
        .with_conn_mut(|conn| {
            conn.execute(
                "UPDATE center_members SET
                    addresses_json = ?1,
                    public_urls_json = ?2
                 WHERE member_id = ?3",
                (
                    r#"["https://priv.tailnet.ts.net","https://fun.tailnet.ts.net","https://public.example.com"]"#,
                    r#"["https://fun.tailnet.ts.net","https://public.example.com"]"#,
                    peer_mid,
                ),
            )?;
            Ok(())
        })
        .unwrap();
    let (st2, opts2) = run_json(
        &app_b,
        Request::builder()
            .uri("/api/admin/connections/options")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st2, StatusCode::OK);
    let peer2 = opts2["group_centers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["is_local"] == false)
        .unwrap();
    let addrs2 = peer2["addresses"].as_array().unwrap();
    assert!(addrs2.iter().any(|a| a["url"] == "https://priv.tailnet.ts.net" && a["kind"] == "tailscale_private"));
    assert!(addrs2.iter().any(|a| a["url"] == "https://fun.tailnet.ts.net" && a["kind"] == "tailscale_funnel"));
    assert!(addrs2.iter().any(|a| a["url"] == "https://public.example.com" && a["kind"] == "public_https"));

    // --- V5 target-hub authorization & config generation on target A (zero cross-origin admin call!) ---
    let target_url = peer_addrs
        .iter()
        .find(|a| a["kind"] == "public_https")
        .unwrap()["url"]
        .as_str()
        .unwrap();
    let (st_tok, issued_a) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/tokens")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "name": "Target A Cloud Agent",
                    "client": "claude_code",
                    "scopes": ["project:read"]
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_tok, StatusCode::OK, "token mint on target A failed: {issued_a}");
    assert!(issued_a["token"].as_str().unwrap().starts_with("lk_"));

    let (st_render, rendered_a) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/connections/config")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "client": "claude_code",
                    "transport": "http",
                    "url": format!("{target_url}/mcp")
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_render, StatusCode::OK, "render on target A failed: {rendered_a}");
    assert!(
        rendered_a.to_string().contains(&format!("{target_url}/mcp")),
        "rendered MCP config must point to target hub A: {rendered_a}"
    );

    // --- V8 & V9: Organize coordination with counted mock LLM ---
    let llm_calls_b = Arc::new(AtomicUsize::new(0));
    let batch_done = compute_batch_key("project", "p1", &["m1".into(), "m2".into()], "r1");
    let batch_inflight = compute_batch_key("project", "p1", &["m3".into()], "r1");
    let batch_new = compute_batch_key("project", "p1", &["m4".into()], "r1");

    // Case 1: Peer A already completed `batch_done` -> B reuses with 0 LLM calls.
    finish_organize_batch(&state_a, &batch_done, "project", "p1", &json!({ "summary": "done-by-A" })).await;
    let d1 = check_before_organize(&state_b, &batch_done, "project", "p1").await;
    assert!(matches!(d1, OrganizeCoordDecision::ReusedCompleted(ref v) if v["summary"] == "done-by-A"));
    assert_eq!(llm_calls_b.load(Ordering::SeqCst), 0);

    // Case 2: Peer A freshly started `batch_inflight` -> B skips without calling LLM.
    let group_a = memobaton_core::centers::get_group(&state_a.store).unwrap().unwrap();
    let _ = center_organize::mark_started(&state_a.store, &batch_inflight, "project", "p1", &group_a.local_member_id).unwrap();
    let d2 = check_before_organize(&state_b, &batch_inflight, "project", "p1").await;
    assert!(matches!(d2, OrganizeCoordDecision::SkippedInProgress(_)));
    assert_eq!(llm_calls_b.load(Ordering::SeqCst), 0);

    // Case 3: Unclaimed `batch_new` -> B runs immediately & announces completed.
    let d3 = check_before_organize(&state_b, &batch_new, "project", "p1").await;
    assert!(matches!(d3, OrganizeCoordDecision::RunLocally));
    llm_calls_b.fetch_add(1, Ordering::SeqCst);
    finish_organize_batch(&state_b, &batch_new, "project", "p1", &json!({ "summary": "done-by-B" })).await;
    assert_eq!(llm_calls_b.load(Ordering::SeqCst), 1);
    let a_saw = center_organize::get_claim(&state_a.store, &batch_new).unwrap().unwrap();
    assert_eq!(a_saw.status, "completed");
    assert_eq!(a_saw.result.unwrap()["summary"], "done-by-B");

    // Case 4: Offline A -> B proceeds independently without blocking.
    task_a.abort();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let batch_offline = compute_batch_key("project", "p1", &["m5".into()], "r1");
    let d4 = check_before_organize(&state_b, &batch_offline, "project", "p1").await;
    assert!(matches!(d4, OrganizeCoordDecision::RunLocally));

    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn cross_center_top_level_navigation_allowed_while_api_stays_blocked() {
    let root = temp_dir("nav");
    let web_dir = root.join("web");
    std::fs::create_dir_all(&web_dir).unwrap();
    std::fs::write(web_dir.join("index.html"), "<!doctype html><title>Hub</title>").unwrap();
    let cfg = ServerConfig {
        data_dir: root.join("data"),
        host: "127.0.0.1".into(),
        port: 0,
        require_token: true,
        web_dir: Some(web_dir),
        ..Default::default()
    };
    let st = AppState::new(&cfg).unwrap();
    let tok = mint_token();
    st.store
        .create_token_with_sources("owner", &tok, &["owner"], "cli", "test", "Owner", None)
        .unwrap();
    let app = build_router(Arc::clone(&st));

    // Top-level cross-site / same-site browser GET document navigations to SPA shell succeed.
    for site in ["cross-site", "same-site"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/")
                    .header("host", "127.0.0.1:8766")
                    .header("sec-fetch-site", site)
                    .header("sec-fetch-mode", "navigate")
                    .header("sec-fetch-dest", "document")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "GET / navigation ({site}) should succeed");
    }

    // API endpoints, POST writes, iframe embeds, and CORS fetches stay strictly blocked.
    for (method, uri, mode, dest) in [
        ("GET", "/api/instance", "cors", "empty"),
        ("GET", "/api/admin/tokens", "cors", "empty"),
        ("POST", "/", "navigate", "document"),
        ("GET", "/", "navigate", "iframe"),
        ("GET", "/", "cors", "empty"),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("host", "127.0.0.1:8766")
                    .header("sec-fetch-site", "cross-site")
                    .header("sec-fetch-mode", mode)
                    .header("sec-fetch-dest", dest)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{method} {uri} ({mode}/{dest}) must stay 403"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn desktop_setup_surfaces_lifecycle_and_switches_remote_only_only_after_pair_succeeds() {
    use axum::{routing::{get, post}, Json};
    use std::sync::Mutex;

    let _g = ENV_LOCK.lock().await;
    let root = temp_dir("desktop-setup");
    let token = "test-control-token-123456";
    let token_file = root.join(".control-token");
    std::fs::write(&token_file, token).unwrap();

    let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let fail_pair = Arc::new(std::sync::atomic::AtomicBool::new(true));

    let calls_s = Arc::clone(&calls);
    let fail_s = Arc::clone(&fail_pair);
    let mock_ctrl = Router::new()
        .route("/control/status", get(|| async {
            Json(json!({ "local_server_lan_enabled": false, "setup_completed": false }))
        }))
        .route("/control/setup-complete", post({
            let calls_s = Arc::clone(&calls_s);
            move || {
                let calls_s = Arc::clone(&calls_s);
                async move {
                    calls_s.lock().unwrap().push(("setup-complete".into(), json!({})));
                    Json(json!({ "ok": true, "setup_completed": true }))
                }
            }
        }))
        .route("/control/remote-only", post({
            let calls_s = Arc::clone(&calls_s);
            let fail_s = Arc::clone(&fail_s);
            move |Json(body): Json<Value>| {
                let calls_s = Arc::clone(&calls_s);
                let fail_s = Arc::clone(&fail_s);
                async move {
                    calls_s.lock().unwrap().push(("remote-only".into(), body));
                    if fail_s.load(Ordering::SeqCst) {
                        (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "链接无效" })))
                    } else {
                        (StatusCode::OK, Json(json!({
                            "ok": true,
                            "mode": "remote_only",
                            "server_url": "https://remote.example",
                            "launch_url": "https://remote.example/#launch=one-time-ticket",
                            "instance_id": "inst-remote",
                            "hub_name": "Remote Hub"
                        })))
                    }
                }
            }
        }));
    let (ctrl_url, ctrl_task) = bind_app(mock_ctrl).await;

    let cfg = ServerConfig {
        data_dir: root.join("data"),
        host: "127.0.0.1".into(),
        port: 0,
        require_token: true,
        ..Default::default()
    };
    std::env::set_var("MEMOBATON_DESKTOP_CONTROL_URL", &ctrl_url);
    std::env::set_var("MEMOBATON_DESKTOP_CONTROL_TOKEN_FILE", &token_file);
    let st = AppState::new(&cfg).unwrap();
    std::env::remove_var("MEMOBATON_DESKTOP_CONTROL_URL");
    std::env::remove_var("MEMOBATON_DESKTOP_CONTROL_TOKEN_FILE");
    let tok = mint_token();
    st.store
        .create_token_with_sources("owner", &tok, &["owner"], "cli", "test", "Owner", None)
        .unwrap();
    let app = build_router(Arc::clone(&st));

    // 1. GET /api/admin/centers exposes desktop_setup_completed: false
    let (st_c, cs) = run_json(
        &app,
        Request::builder()
            .uri("/api/admin/centers")
            .header(header::AUTHORIZATION, format!("Bearer {tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_c, StatusCode::OK);
    assert_eq!(cs["desktop_host_managed"], true);
    assert_eq!(cs["desktop_setup_completed"], false);

    // 2. standalone calls /control/setup-complete
    let (st_sa, sa) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/desktop/setup")
            .header(header::AUTHORIZATION, format!("Bearer {tok}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "mode": "standalone" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_sa, StatusCode::OK, "standalone failed: {sa}");
    assert!(calls.lock().unwrap().iter().any(|(k, _)| k == "setup-complete"));

    // 3. Failing remote_only returns 400 directly (desktop host keeps local mode intact)
    let (st_fail, _) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/desktop/setup")
            .header(header::AUTHORIZATION, format!("Bearer {tok}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "mode": "remote_only", "url": "https://remote.example/#pair=bad" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_fail, StatusCode::BAD_REQUEST);

    // 4. Succeeding remote_only calls /control/remote-only directly and returns remote_url + launch_url
    fail_pair.store(false, Ordering::SeqCst);
    let (st_ok, ok_body) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/desktop/setup")
            .header(header::AUTHORIZATION, format!("Bearer {tok}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "mode": "remote_only", "url": "https://remote.example/#pair=good" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK, "remote_only failed: {ok_body}");
    assert_eq!(ok_body["remote_url"], "https://remote.example");
    assert_eq!(ok_body["launch_url"], "https://remote.example/#launch=one-time-ticket");
    assert_eq!(calls.lock().unwrap().iter().filter(|(k, _)| k == "remote-only").count(), 2);

    ctrl_task.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn unified_group_agent_management_three_centers_end_to_end() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("group-agents");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));
    let (state_c, app_c, tok_c) = spawn_hub(root.join("c"));
    let (url_a, task_a) = bind_app(app_a.clone()).await;
    let (url_b, task_b) = bind_app(app_b.clone()).await;
    let (url_c, task_c) = bind_app(app_c.clone()).await;

    // 1. Standalone check: unjoined Hub A returns joined=false, agents=[]
    let (st_alone, alone) = run_json(
        &app_a,
        Request::builder()
            .uri("/api/admin/centers/agents")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_alone, StatusCode::OK);
    assert_eq!(alone["joined"], false);
    assert_eq!(alone["agents"].as_array().unwrap().len(), 0);

    // Enable agent access + set hub names on A, B, C
    for (app, tok, name) in [(&app_a, &tok_a, "MacBook A"), (&app_b, &tok_b, "OldPhone B"), (&app_c, &tok_c, "Windows C")] {
        let (st, _) = run_json(
            app,
            Request::builder()
                .method("POST")
                .uri("/api/admin/hub-name")
                .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                .header("X-MemoBaton-Admin", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "name": name }).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let (st2, _) = run_json(
            app,
            Request::builder()
                .method("POST")
                .uri("/api/admin/agents/access")
                .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                .header("X-MemoBaton-Admin", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "enabled": true }).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(st2, StatusCode::OK);
    }

    // Form 3-center group: B joins A, C joins A; sync so A, B, C discover each other
    let (_, inv_ab) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/invites")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "base_url": url_a, "display_name": "MacBook A" }).to_string()))
            .unwrap(),
    )
    .await;
    run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": inv_ab["url"], "display_name": "OldPhone B" }).to_string()))
            .unwrap(),
    )
    .await;

    let (_, inv_ac) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/invites")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "base_url": url_a, "display_name": "MacBook A" }).to_string()))
            .unwrap(),
    )
    .await;
    run_json(
        &app_c,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join")
            .header(header::AUTHORIZATION, format!("Bearer {tok_c}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": inv_ac["url"], "display_name": "Windows C" }).to_string()))
            .unwrap(),
    )
    .await;

    async fn settle_exchange(states: &[&Arc<AppState>]) {
        for _ in 0..3 {
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            for st in states {
                let _ = memobaton_server::api::centers::run_exchange_pass(st).await;
            }
        }
    }

    // 1b. After A, B, C join and settle BEFORE creating any Agent, ALL 3 hubs must return 0 agents
    // (no internal `center:exchange` tokens leaked into unified Agent management!).
    settle_exchange(&[&state_a, &state_b, &state_c]).await;
    for (label, app, tok) in [("A", &app_a, &tok_a), ("B", &app_b, &tok_b), ("C", &app_c, &tok_c)] {
        let (st, res) = run_json(
            app,
            Request::builder()
                .uri("/api/admin/centers/agents")
                .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(res["joined"], true);
        assert_eq!(
            res["agents"].as_array().unwrap().len(),
            0,
            "hub {label} must not leak center:exchange credentials as agents: {res}"
        );
    }

    // 2. Hub B creates Muse with project:read only
    let (st_m, muse) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/tokens")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "name": "Muse",
                "display_name": "Muse",
                "client": "mcp",
                "scopes": ["project:read"]
            }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_m, StatusCode::OK, "create Muse failed: {muse}");
    let muse_tok_b = muse["token"].as_str().unwrap().to_string();
    let muse_id = muse["agent_id"].as_str().unwrap().to_string();

    // Sync all online pairs so gossip/acks settle
    settle_exchange(&[&state_a, &state_b, &state_c]).await;

    // Both A and C see Muse attached to OldPhone B!
    for (label, app, tok) in [("A", &app_a, &tok_a), ("C", &app_c, &tok_c)] {
        let (st, res) = run_json(
            app,
            Request::builder()
                .uri("/api/admin/centers/agents")
                .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(res["joined"], true);
        let found = res["agents"].as_array().unwrap().iter().find(|a| a["agent_id"] == muse_id).unwrap();
        assert_eq!(found["display_name"], "Muse", "hub {label} should see Muse");
        assert_eq!(found["attachments"][0]["center_name"], "OldPhone B");
    }

    // Original Muse token works on Hub B /api/projects (200) and denied on POST /api/todos (403)
    let (st_p1, _) = run_json(
        &app_b,
        Request::builder().uri("/api/projects").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).body(Body::empty()).unwrap(),
    ).await;
    assert_eq!(st_p1, StatusCode::OK);
    let (st_t1, _) = run_json(
        &app_b,
        Request::builder().method("POST").uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).header(header::CONTENT_TYPE, "application/json").body(Body::from(json!({ "title": "t1" }).to_string())).unwrap(),
    ).await;
    assert_eq!(st_t1, StatusCode::FORBIDDEN);

    // 3. Hub A edits Muse scopes -> remove project:read, grant commitments:write + commitments:read
    let (st_edit, _) = run_json(
        &app_a,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/admin/centers/agents/{muse_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "scopes": ["project:write", "commitments:read", "commitments:write"] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_edit, StatusCode::OK);
    settle_exchange(&[&state_a, &state_b, &state_c]).await;

    // Original Muse token on B now gets 403 on /api/projects and 200 on POST /api/todos!
    let (st_p2, _) = run_json(
        &app_b,
        Request::builder().uri("/api/projects").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).body(Body::empty()).unwrap(),
    ).await;
    assert_eq!(st_p2, StatusCode::FORBIDDEN, "Hub B must enforce removed project:read");
    let (st_t2, _) = run_json(
        &app_b,
        Request::builder().method("POST").uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).header(header::CONTENT_TYPE, "application/json").body(Body::from(json!({ "title": "From Muse" }).to_string())).unwrap(),
    ).await;
    assert_eq!(st_t2, StatusCode::OK, "Hub B must enforce newly granted commitments:write");

    // 4. Hub C modifies Muse sync_policy -> verify on Hub B's real /mcp get_my_permissions!
    settle_exchange(&[&state_a, &state_b, &state_c]).await;
    let (st_sp, _) = run_json(
        &app_c,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/admin/centers/agents/{muse_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_c}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "sync_policy": {
                    "sync_on_turn": true,
                    "sync_scheduled": true,
                    "schedule_times": ["09:30", "21:00"],
                    "history_backfill_days": 7
                }
            }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_sp, StatusCode::OK);
    settle_exchange(&[&state_c, &state_a, &state_b]).await;

    let (st_mcp, mcp_res) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": { "name": "get_my_permissions", "arguments": {} }
            }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_mcp, StatusCode::OK);
    let mcp_text = mcp_res.to_string();
    assert!(mcp_text.contains("09:30") && mcp_text.contains("21:00"), "MCP get_my_permissions must reflect synced policy: {mcp_text}");

    // 4b. P2-1 regression: clearing sync_policy to null on C must delete local agent.sync_policy.<id> on B!
    let (st_clr, clr_res) = run_json(
        &app_c,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/admin/centers/agents/{muse_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_c}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "sync_policy": Value::Null }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_clr, StatusCode::OK);
    assert!(clr_res["agent"]["sync_policy"].is_null());
    settle_exchange(&[&state_c, &state_a, &state_b]).await;
    let (st_mcp2, mcp_res2) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": { "name": "get_my_permissions", "arguments": {} }
            }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_mcp2, StatusCode::OK);
    let mcp_sp = &mcp_res2["result"]["structuredContent"]["sync_policy"];
    assert_eq!(mcp_sp["schedule_times"], json!([]), "Cleared sync_policy must remove old schedule_times on B: {mcp_res2}");
    assert_eq!(mcp_sp["sync_scheduled"], json!(false), "Cleared sync_policy must disable sync_scheduled on B: {mcp_res2}");

    // 4c. P1-3 regression: specific project scope (proj-alpha -> proj-beta) and allowed_sources sync & enforcement!
    for pid in ["proj-alpha", "proj-beta"] {
        let (st_cp, _) = run_json(
            &app_a,
            Request::builder()
                .method("POST")
                .uri("/api/projects")
                .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
                .header("X-MemoBaton-Admin", "1")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({ "id": pid, "display_name": pid }).to_string()))
                .unwrap(),
        )
        .await;
        assert_eq!(st_cp, StatusCode::OK);
    }
    settle_exchange(&[&state_a, &state_b, &state_c]).await;
    let (st_pa, _) = run_json(
        &app_a,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/admin/centers/agents/{muse_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "scopes": ["project:read", "project:proj-alpha", "commitments:read", "commitments:write"],
                "allowed_sources": ["agent:src-a"]
            }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_pa, StatusCode::OK);
    settle_exchange(&[&state_a, &state_b, &state_c]).await;
    assert_eq!(run_json(&app_b, Request::builder().uri("/api/projects/proj-alpha").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).body(Body::empty()).unwrap()).await.0, StatusCode::OK);
    assert_eq!(run_json(&app_b, Request::builder().uri("/api/projects/proj-beta").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).body(Body::empty()).unwrap()).await.0, StatusCode::FORBIDDEN);
    let (_, plist_a) = run_json(&app_b, Request::builder().uri("/api/projects").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).body(Body::empty()).unwrap()).await;
    let pids_a: Vec<&str> = plist_a["items"].as_array().unwrap().iter().filter_map(|i| i["id"].as_str()).collect();
    assert_eq!(pids_a, vec!["proj-alpha"]);
    let (_, ag_view) = run_json(&app_b, Request::builder().uri("/api/admin/centers/agents").header(header::AUTHORIZATION, format!("Bearer {tok_b}")).body(Body::empty()).unwrap()).await;
    let muse_view = ag_view["agents"].as_array().unwrap().iter().find(|a| a["agent_id"] == muse_id).unwrap();
    assert_eq!(muse_view["allowed_sources"], json!(["agent:src-a"]));

    // Switch Muse from proj-alpha to proj-beta and clear allowed_sources back to null
    let (st_pb, _) = run_json(
        &app_a,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/admin/centers/agents/{muse_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({
                "scopes": ["project:read", "project:proj-beta", "commitments:read", "commitments:write"],
                "allowed_sources": Value::Null
            }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_pb, StatusCode::OK);
    settle_exchange(&[&state_a, &state_b, &state_c]).await;
    assert_eq!(run_json(&app_b, Request::builder().uri("/api/projects/proj-beta").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).body(Body::empty()).unwrap()).await.0, StatusCode::OK);
    assert_eq!(run_json(&app_b, Request::builder().uri("/api/projects/proj-alpha").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).body(Body::empty()).unwrap()).await.0, StatusCode::FORBIDDEN);

    // 5. Hub A pauses Muse -> Hub B returns 401; Hub A resumes Muse -> Hub B returns 200 again!
    run_json(
        &app_a,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/admin/centers/agents/{muse_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "status": "paused" }).to_string()))
            .unwrap(),
    )
    .await;
    settle_exchange(&[&state_a, &state_b, &state_c]).await;
    let (st_paused, _) = run_json(
        &app_b,
        Request::builder().uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).body(Body::empty()).unwrap(),
    ).await;
    assert_eq!(st_paused, StatusCode::UNAUTHORIZED, "Paused Muse must be rejected");

    run_json(
        &app_a,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/admin/centers/agents/{muse_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "status": "active" }).to_string()))
            .unwrap(),
    )
    .await;
    settle_exchange(&[&state_a, &state_b, &state_c]).await;
    let (st_resumed, _) = run_json(
        &app_b,
        Request::builder().uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).body(Body::empty()).unwrap(),
    ).await;
    assert_eq!(st_resumed, StatusCode::OK, "Resumed Muse must work again with original token");

    // 6. Hub B offline while Hub A revokes Muse -> A shows sync_pending=true -> B reconnects -> permanently revoked
    task_b.abort();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    run_json(
        &app_a,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/admin/centers/agents/{muse_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    let (_, pending_view) = run_json(
        &app_a,
        Request::builder().uri("/api/admin/centers/agents").header(header::AUTHORIZATION, format!("Bearer {tok_a}")).body(Body::empty()).unwrap(),
    ).await;
    let muse_pending = pending_view["agents"].as_array().unwrap().iter().find(|a| a["agent_id"] == muse_id).unwrap();
    assert_eq!(muse_pending["status"], "revoked");
    assert_eq!(muse_pending["attachments"][0]["sync_pending"], true, "Offline B attachment must show sync_pending=true");

    // Bring B back on a fresh listener and exchange -> B revokes locally and syncs ack back to A
    let (url_b2, task_b2) = bind_app(app_b.clone()).await;
    let _ = state_a.store.with_conn_mut(|conn| {
        conn.execute(
            "UPDATE center_members SET addresses_json = ?1, active_address = ?2 WHERE instance_id = ?3",
            (json!([url_b2]).to_string(), url_b2, state_b.instance_id.clone()),
        )?;
        Ok(())
    });
    settle_exchange(&[&state_a, &state_b]).await;
    let (st_revoked_b, _) = run_json(
        &app_b,
        Request::builder().uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {muse_tok_b}")).body(Body::empty()).unwrap(),
    ).await;
    assert_eq!(st_revoked_b, StatusCode::UNAUTHORIZED, "Reconnected B must permanently revoke Muse");
    let (_, cleared_view) = run_json(
        &app_a,
        Request::builder().uri("/api/admin/centers/agents").header(header::AUTHORIZATION, format!("Bearer {tok_a}")).body(Body::empty()).unwrap(),
    ).await;
    let muse_cleared = cleared_view["agents"].as_array().unwrap().iter().find(|a| a["agent_id"] == muse_id).unwrap();
    assert_eq!(muse_cleared["attachments"][0]["sync_pending"], false, "Reconnected B ack must clear sync_pending");

    // 7. Multi-attachment Codex (A + B), shared edit from C, detach B only, attach C inheriting grant, revoke all
    let (_, codex_a) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/tokens")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "name": "Codex-Mac", "display_name": "Codex", "client": "codex", "scopes": ["project:read"] }).to_string()))
            .unwrap(),
    )
    .await;
    let codex_id = codex_a["agent_id"].as_str().unwrap().to_string();
    let codex_tok_a = codex_a["token"].as_str().unwrap().to_string();
    let _ = memobaton_server::api::centers::run_exchange_pass(&state_a).await;
    let _ = memobaton_server::api::centers::run_exchange_pass(&state_b).await;

    // P1-2 regression: Attach B explicitly reusing codex_id WITH conflicting scopes;
    // backend must inherit authoritative group scopes (["project:read"]) so response AND enforcement match!
    let (st_cb, codex_b) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/tokens")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "name": "Codex-B", "client": "codex", "scopes": ["commitments:read"], "agent_id": codex_id }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_cb, StatusCode::OK, "attach Codex-B failed: {codex_b}");
    assert_eq!(codex_b["scopes"], json!(["project:read"]), "response scopes must match inherited group scopes: {codex_b}");
    let codex_tok_b = codex_b["token"].as_str().unwrap().to_string();
    let codex_att_b = codex_b["attachment_id"].as_str().unwrap().to_string();
    assert_ne!(codex_tok_a, codex_tok_b);
    assert_eq!(run_json(&app_b, Request::builder().uri("/api/projects").header(header::AUTHORIZATION, format!("Bearer {codex_tok_b}")).body(Body::empty()).unwrap()).await.0, StatusCode::OK);
    assert_eq!(run_json(&app_b, Request::builder().uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {codex_tok_b}")).body(Body::empty()).unwrap()).await.0, StatusCode::FORBIDDEN);

    // Sync so C sees both attachments, then C updates Codex scopes to commitments:read only
    for _ in 0..2 {
        let _ = memobaton_server::api::centers::run_exchange_pass(&state_a).await;
        let _ = memobaton_server::api::centers::run_exchange_pass(&state_b).await;
        let _ = memobaton_server::api::centers::run_exchange_pass(&state_c).await;
    }
    run_json(
        &app_c,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/admin/centers/agents/{codex_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_c}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "scopes": ["commitments:read"] }).to_string()))
            .unwrap(),
    )
    .await;
    settle_exchange(&[&state_a, &state_b, &state_c]).await;
    // Both A & B enforce new scopes
    for (app, tok) in [(&app_a, &codex_tok_a), (&app_b, &codex_tok_b)] {
        assert_eq!(run_json(app, Request::builder().uri("/api/projects").header(header::AUTHORIZATION, format!("Bearer {tok}")).body(Body::empty()).unwrap()).await.0, StatusCode::FORBIDDEN);
        assert_eq!(run_json(app, Request::builder().uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {tok}")).body(Body::empty()).unwrap()).await.0, StatusCode::OK);
    }

    // Detach ONLY B's attachment from A -> B revoked, A stays active!
    run_json(
        &app_a,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/admin/centers/agents/{codex_id}/attachments/{codex_att_b}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    settle_exchange(&[&state_a, &state_b]).await;
    assert_eq!(run_json(&app_b, Request::builder().uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {codex_tok_b}")).body(Body::empty()).unwrap()).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(run_json(&app_a, Request::builder().uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {codex_tok_a}")).body(Body::empty()).unwrap()).await.0, StatusCode::OK);

    // Switch / attach on C inheriting Codex's shared grant (commitments:read)
    let (st_cc, codex_c) = run_json(
        &app_c,
        Request::builder()
            .method("POST")
            .uri("/api/admin/tokens")
            .header(header::AUTHORIZATION, format!("Bearer {tok_c}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "name": "Codex-Win", "client": "codex", "scopes": [], "agent_id": codex_id }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_cc, StatusCode::OK);
    let codex_tok_c = codex_c["token"].as_str().unwrap().to_string();
    assert_eq!(run_json(&app_c, Request::builder().uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {codex_tok_c}")).body(Body::empty()).unwrap()).await.0, StatusCode::OK);

    // Revoke entire Codex from A -> both A & C permanently stop working!
    let _ = memobaton_server::api::centers::run_exchange_pass(&state_c).await;
    let _ = memobaton_server::api::centers::run_exchange_pass(&state_a).await;
    run_json(
        &app_a,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/admin/centers/agents/{codex_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    settle_exchange(&[&state_a, &state_c]).await;
    assert_eq!(run_json(&app_a, Request::builder().uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {codex_tok_a}")).body(Body::empty()).unwrap()).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(run_json(&app_c, Request::builder().uri("/api/todos").header(header::AUTHORIZATION, format!("Bearer {codex_tok_c}")).body(Body::empty()).unwrap()).await.0, StatusCode::UNAUTHORIZED);

    task_a.abort();
    task_b2.abort();
    task_c.abort();
    let _ = url_b;
    let _ = url_c;
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}

struct CountingMockLlm {
    calls: Arc<AtomicUsize>,
    reply_json: String,
}

impl memobaton_core::llm::LlmProvider for CountingMockLlm {
    fn model_name(&self) -> String {
        "mock-counted-1".into()
    }

    fn is_local(&self) -> bool {
        true
    }

    fn chat<'a>(
        &'a self,
        _messages: &'a [memobaton_core::llm::ChatMessage],
        _max_tokens: Option<u32>,
        _temperature: Option<f32>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<memobaton_core::llm::LlmReply, memobaton_core::llm::LlmError>,
                > + Send
                + 'a,
        >,
    > {
        let calls = Arc::clone(&self.calls);
        let text = self.reply_json.clone();
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(memobaton_core::llm::LlmReply {
                text,
                model: "mock-counted-1".into(),
            })
        })
    }
}

#[tokio::test]
async fn batch_3a_real_project_and_voice_organize_coordination() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("b3a");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));
    let (url_a, task_a) = bind_app(app_a.clone()).await;
    let (url_b, task_b) = bind_app(app_b.clone()).await;

    let (_, inv) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/invites")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "base_url": url_a, "display_name": "Hub A" }).to_string()))
            .unwrap(),
    )
    .await;
    let (st_j, _) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": inv["url"], "display_name": "Hub B" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_j, StatusCode::OK);
    // Record B's URL on A so bidirectional exchange works.
    let a_mem_b = memobaton_core::centers::list_members(&state_a.store).unwrap()[0].member_id.clone();
    let _ = memobaton_core::centers::update_member_addresses(&state_a.store, &a_mem_b, vec![url_b]);

    let calls_a_proj = Arc::new(AtomicUsize::new(0));
    let calls_b_proj = Arc::new(AtomicUsize::new(0));
    let proj_reply = json!({
        "summary": "来自 A 的项目总结",
        "overview": "已完成 3A 接入",
        "progress": ["wired coordinator"],
        "decisions": ["reuse summary"],
        "handoff_context": "继续 3B"
    })
    .to_string();
    state_a.organizer.set_provider_override(Some(Arc::new(CountingMockLlm {
        calls: Arc::clone(&calls_a_proj),
        reply_json: proj_reply.clone(),
    })));
    state_b.organizer.set_provider_override(Some(Arc::new(CountingMockLlm {
        calls: Arc::clone(&calls_b_proj),
        reply_json: proj_reply,
    })));
    state_a.organizer.stop();
    state_b.organizer.stop();

    // Seed project + agent material on A and sync to B.
    let (st_p, _) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/projects")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "id": "proj-coord", "display_name": "Coord" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_p, StatusCode::OK);
    let agent_tok = mint_token();
    state_a
        .store
        .create_token_with_sources("coder", &agent_tok, &["project:write", "project:read"], "agent", "test", "Coder", None)
        .unwrap();
    let owner_p = state_a.store.verify_token(&tok_a).unwrap().unwrap();
    state_a
        .store
        .handoff(
            &owner_p,
            "report",
            &json!({
                "project_id": "proj-coord",
                "session_id": "s1",
                "agent": "coder",
                "description": "完成方案确认",
                "turn": {
                    "id": "m-3a-1",
                    "user": "我们按最简方案实现 3A 协调。",
                    "reply": "已确认，直接复用 organize_coord。",
                    "source": "original"
                }
            }),
        )
        .unwrap();
    let _ = memobaton_server::api::centers::run_exchange_pass(&state_b).await;
    let _ = memobaton_server::api::centers::run_exchange_pass(&state_a).await;

    // 1. Real POST /api/projects/proj-coord/organize on Hub A runs LLM once.
    let (st_oa, res_oa) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/projects/proj-coord/organize")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_oa, StatusCode::OK, "org A failed: {res_oa}");
    assert_eq!(res_oa["status"], "organized");
    assert_eq!(calls_a_proj.load(Ordering::SeqCst), 1);

    // 2. Real POST /api/projects/proj-coord/organize on Hub B reuses A's result with 0 LLM calls!
    let (st_ob, res_ob) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/projects/proj-coord/organize")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_ob, StatusCode::OK, "org B failed: {res_ob}");
    assert_eq!(res_ob["status"], "reused_from_peer", "expected peer reuse: {res_ob}");
    assert_eq!(calls_b_proj.load(Ordering::SeqCst), 0, "Hub B must make 0 LLM calls when reusing");

    let (st_det, det_b) = run_json(
        &app_b,
        Request::builder()
            .uri("/api/projects/proj-coord")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_det, StatusCode::OK);
    assert_eq!(det_b["organized_summary"]["summary"], "来自 A 的项目总结");

    // 3. Real voice organize coordination via POST /api/admin/organize.
    let calls_a_voice = Arc::new(AtomicUsize::new(0));
    let calls_b_voice = Arc::new(AtomicUsize::new(0));
    let voice_reply = json!({
        "continuation": "none",
        "new_items": [
            {
                "title": "讨论上线计划",
                "summary": "团队确认明天上线。",
                "kind": "summary",
                "start_line": 1,
                "end_line": 1
            }
        ]
    })
    .to_string();
    state_a.organizer.set_provider_override(Some(Arc::new(CountingMockLlm {
        calls: Arc::clone(&calls_a_voice),
        reply_json: voice_reply.clone(),
    })));
    state_b.organizer.set_provider_override(Some(Arc::new(CountingMockLlm {
        calls: Arc::clone(&calls_b_voice),
        reply_json: voice_reply,
    })));
    state_a.organizer.stop();
    state_b.organizer.stop();

    state_a
        .store
        .with_conn_mut(|c| {
            c.execute("INSERT OR IGNORE INTO sources(name, kind) VALUES ('mic-va', 'mic')", [])?;
            c.execute(
                "INSERT INTO segments(source_id, started_at, ended_at, text)
                 VALUES ((SELECT id FROM sources WHERE name='mic-va'), '2027-01-02T09:00:00Z', '2027-01-02T09:00:05Z', '团队确认明天上线')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let _ = memobaton_server::api::centers::run_exchange_pass(&state_b).await;

    let (st_va, res_va) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/organize")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_va, StatusCode::OK, "voice org A failed: {res_va}");
    assert_eq!(res_va["ok"], true, "voice org A result not ok: {res_va}");
    assert!(calls_a_voice.load(Ordering::SeqCst) >= 1, "Hub A must organize locally: {res_va}");

    let (st_vb, res_vb) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/organize")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_vb, StatusCode::OK, "voice org B failed: {res_vb}");
    assert_eq!(calls_b_voice.load(Ordering::SeqCst), 0, "Hub B voice organize must make 0 LLM calls: {res_vb}");
    assert_eq!(res_vb["pending"], 0, "Hub B pending segments should drop to 0 after reuse: {res_vb}");

    // 4. Offline peer fallback: stop Hub A, seed a new project material on B, verify B runs locally without blocking.
    task_a.abort();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    state_b.organizer.set_provider_override(Some(Arc::new(CountingMockLlm {
        calls: Arc::clone(&calls_b_proj),
        reply_json: proj_reply_offline(),
    })));
    state_b.organizer.stop();
    let owner_b = state_b.store.verify_token(&tok_b).unwrap().unwrap();
    state_b
        .store
        .handoff(
            &owner_b,
            "report",
            &json!({
                "project_id": "proj-coord",
                "session_id": "s2",
                "agent": "coder",
                "description": "离线补充",
                "turn": {
                    "id": "m-3a-2",
                    "user": "对端离线时本地直接整理。",
                    "reply": "好的，已回退本地处理。",
                    "source": "original"
                }
            }),
        )
        .unwrap();
    let (st_off, res_off) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/projects/proj-coord/organize")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_off, StatusCode::OK, "offline org B failed: {res_off}");
    assert_eq!(res_off["status"], "organized");
    assert_eq!(calls_b_proj.load(Ordering::SeqCst), 1);

    task_b.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}

fn proj_reply_offline() -> String {
    json!({
        "summary": "离线本地整理完成",
        "overview": "ok",
        "progress": [],
        "decisions": [],
        "handoff_context": ""
    })
    .to_string()
}

#[tokio::test]
async fn offline_split_brain_voice_organize_converges_to_one_memory() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("splitbrain");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));
    let (url_a, task_a) = bind_app(app_a.clone()).await;

    let (_, inv) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/invites")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "base_url": url_a, "display_name": "Hub A" }).to_string()))
            .unwrap(),
    )
    .await;
    let (st_j, _) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": inv["url"], "display_name": "Hub B" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_j, StatusCode::OK);

    // Seed one transcript segment on A and sync it to B while online.
    state_a
        .store
        .with_conn_mut(|c| {
            c.execute("INSERT OR IGNORE INTO sources(name, kind) VALUES ('mic-sb', 'mic')", [])?;
            c.execute(
                "INSERT INTO segments(source_id, started_at, ended_at, text)
                 VALUES ((SELECT id FROM sources WHERE name='mic-sb'), '2027-01-02T10:00:00Z', '2027-01-02T10:00:05Z', '团队确认明天上线')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let _ = memobaton_server::api::centers::run_exchange_pass(&state_b).await;

    // Disconnect both hubs completely.
    task_a.abort();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    let calls_a = Arc::new(AtomicUsize::new(0));
    let calls_b = Arc::new(AtomicUsize::new(0));
    state_a.organizer.set_provider_override(Some(Arc::new(CountingMockLlm {
        calls: Arc::clone(&calls_a),
        reply_json: json!({
            "continuation": "none",
            "new_items": [{ "title": "上线计划", "summary": "团队确认明天上线。", "kind": "summary", "start_line": 1, "end_line": 1 }]
        })
        .to_string(),
    })));
    state_b.organizer.set_provider_override(Some(Arc::new(CountingMockLlm {
        calls: Arc::clone(&calls_b),
        reply_json: json!({
            "continuation": "none",
            "new_items": [{ "title": "上线计划", "summary": "团队确认明日上线。", "kind": "summary", "start_line": 1, "end_line": 1 }]
        })
        .to_string(),
    })));
    state_a.organizer.stop();
    state_b.organizer.stop();

    // Organize the same segment offline on both A and B.
    let (st_oa, res_oa) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/organize")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_oa, StatusCode::OK);
    assert_eq!(res_oa["ok"], true, "offline org A failed: {res_oa}");

    let (st_ob, res_ob) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/organize")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_ob, StatusCode::OK);
    assert_eq!(res_ob["ok"], true, "offline org B failed: {res_ob}");

    // Reconnect and run 3 rounds of bidirectional exchange.
    let (url_a2, task_a2) = bind_app(app_a.clone()).await;
    let (url_b2, task_b2) = bind_app(app_b.clone()).await;
    let b_mem_a = memobaton_core::centers::list_members(&state_b.store).unwrap()[0].member_id.clone();
    let a_mem_b = memobaton_core::centers::list_members(&state_a.store).unwrap()[0].member_id.clone();
    let _ = memobaton_core::centers::update_member_addresses(&state_b.store, &b_mem_a, vec![url_a2]);
    let _ = memobaton_core::centers::update_member_addresses(&state_a.store, &a_mem_b, vec![url_b2]);
    for _ in 0..3 {
        let _ = memobaton_server::api::centers::run_exchange_pass(&state_a).await;
        let _ = memobaton_server::api::centers::run_exchange_pass(&state_b).await;
    }

    let list_texts = |st: &Arc<AppState>| -> Vec<String> {
        st.store
            .with_conn(|c| {
                let mut stmt = c.prepare("SELECT text FROM memories ORDER BY id ASC")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .unwrap()
    };
    let texts_a = list_texts(&state_a);
    let texts_b = list_texts(&state_b);
    assert_eq!(texts_a.len(), 1, "Hub A must converge to 1 memory, got: {texts_a:?}");
    assert_eq!(texts_b.len(), 1, "Hub B must converge to 1 memory, got: {texts_b:?}");
    assert_eq!(texts_a, texts_b, "Hub A and B must converge to the exact same memory text");

    task_a2.abort();
    task_b2.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}
