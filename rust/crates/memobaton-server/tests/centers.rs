//! Multi-Center Stage 1A integration tests covering V0, 1A Core (one-way inbound), V1, V6, and V12.

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use memobaton_core::centers::{self, CENTER_EXCHANGE_SCOPE};
use memobaton_core::pairing::{claim_pairing_link, create_mobile_management_link, ClaimPairingRequest, CreatePairingRequest, PairingPurpose};
use memobaton_core::recovery::{create_backup, restore_snapshot};
use memobaton_core::store::mint_token;
use memobaton_server::api::centers::run_exchange_pass;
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
        "memobaton-centers-srv-{label}-{}-{}",
        std::process::id(),
        hex::encode(b)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn spawn_test_hub(data_dir: PathBuf, port: u16) -> (Arc<AppState>, Router, String) {
    let cfg = ServerConfig {
        data_dir,
        host: "127.0.0.1".into(),
        port,
        require_token: true,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let owner_tok = mint_token();
    state
        .store
        .create_token_with_sources("owner", &owner_tok, &["owner"], "cli", "test", "Owner", None)
        .unwrap();
    let app = build_router(Arc::clone(&state));
    (state, app, owner_tok)
}

async fn run_json(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, val)
}

async fn bind_router(app: Router, addr: &str) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind(addr).await.unwrap();
    let bound = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{bound}"), handle)
}

#[tokio::test]
async fn stage_1a_v0_v1_v6_v12_end_to_end() {
    let _env_guard = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("e2e");
    let dir_a = root.join("hub-a");
    let dir_b = root.join("hub-b");
    let dir_d = root.join("rogue-d");

    let (state_a, app_a, tok_a) = spawn_test_hub(dir_a.clone(), 0);
    let (state_b, app_b, tok_b) = spawn_test_hub(dir_b.clone(), 0);
    let (_state_d, app_d, _tok_d) = spawn_test_hub(dir_d.clone(), 0);

    // Only Hub A listens on TCP; Hub B has NO inbound listener!
    let (url_a, task_a) = bind_router(app_a.clone(), "127.0.0.1:0").await;
    let port_a: u16 = url_a.rsplit(':').next().unwrap().parse().unwrap();

    // --- V0: Single-center isolation + ordinary pairing never joins a center group ---
    let pass_idle = run_exchange_pass(&state_b).await;
    assert!(pass_idle.is_empty());

    let owner_p = state_a.store.verify_token(&tok_a).unwrap().unwrap();
    let mobile_link = create_mobile_management_link(
        &state_a.store,
        CreatePairingRequest {
            purpose: PairingPurpose::MobileClient,
            name: Some("phone1".into()),
            display_name: Some("Phone".into()),
            scopes: None,
            allowed_sources: None,
            ttl_secs: Some(600),
            base_url: Some(url_a.clone()),
        },
        &owner_p,
    )
    .unwrap();
    let _ = claim_pairing_link(
        &state_a.store,
        ClaimPairingRequest {
            secret: mobile_link.secret,
            expected_purpose: Some(PairingPurpose::MobileClient),
            expected_instance_id: Some(state_a.instance_id.clone()),
            device_name: Some("Phone".into()),
        },
    )
    .unwrap();
    assert!(centers::get_group(&state_a.store).unwrap().is_none());
    assert!(centers::list_members(&state_a.store).unwrap().is_empty());

    // --- 1A Core: A invites B, B previews & joins over one-way inbound ---
    let (st, inv) = run_json(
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
    assert_eq!(st, StatusCode::OK);
    let invite_url = inv["url"].as_str().unwrap().to_string();

    let (st, preview) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join/preview")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": invite_url }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(preview["valid"], true);
    assert_eq!(preview["issuer_instance_id"], state_a.instance_id);
    assert_eq!(preview["sync_scope"], "stage_1a_status");

    let (st, joined) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": invite_url, "display_name": "Hub B" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let member_a_id = joined["member"]["member_id"].as_str().unwrap().to_string();
    assert_eq!(joined["member"]["status"], "active");

    // Reusing the invite with a fresh joiner fails with 409.
    let (st, _) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "url": invite_url, "display_name": "Hub B2" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);

    // Bidirectional state awareness: update hub name on A and B, run ONE exchange from B -> A.
    let (st, _) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/admin/hub-name")
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "name": "Studio Mac" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri("/api/admin/hub-name")
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "name": "Pixel Phone" }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let pass = run_exchange_pass(&state_b).await;
    assert_eq!(pass.len(), 1);
    assert_eq!(pass[0]["ok"], true);
    assert_eq!(pass[0]["remote_state_seq"], 1);
    assert_eq!(pass[0]["acked_state_seq"], 1);

    let members_a = centers::list_members(&state_a.store).unwrap();
    assert_eq!(members_a[0].remote_state_seq, 1);
    assert_eq!(members_a[0].display_name, "Pixel Phone");
    let member_b_id_on_a = members_a[0].member_id.clone();

    // --- V1: Rogue center D takes A's exact old port -> B rejects address without leaking ---
    task_a.abort();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let (_url_d, task_d) = bind_router(app_d, &format!("127.0.0.1:{port_a}")).await;
    let pass_rogue = run_exchange_pass(&state_b).await;
    assert_eq!(pass_rogue[0]["ok"], false);
    let peer_after_rogue = centers::list_members(&state_b.store).unwrap().pop().unwrap();
    assert!(peer_after_rogue.rejected_addresses.contains(&url_a));
    task_d.abort();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // --- V12: Permanent move to new port + dual-address fallback [dead_url, live_url] ---
    let (url_a_new, task_a_new) = bind_router(app_a.clone(), "127.0.0.1:0").await;
    let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_url = format!("http://{}", dead_listener.local_addr().unwrap());
    drop(dead_listener);

    let (st, updated) = run_json(
        &app_b,
        Request::builder()
            .method("POST")
            .uri(format!("/api/admin/centers/members/{member_a_id}/addresses"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({ "addresses": [dead_url, url_a_new] }).to_string()))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(updated["member"]["active_address"], url_a_new);

    // --- V6: center:exchange token gets 403 on admin/memory/project/mcp routes ---
    let exchange_tok = mint_token();
    state_a
        .store
        .create_token_with_sources(
            "test-exchange",
            &exchange_tok,
            &[CENTER_EXCHANGE_SCOPE],
            "center-member",
            "test",
            "Exch",
            None,
        )
        .unwrap();
    for uri in ["/api/admin/centers", "/api/memories", "/api/projects"] {
        let (st, _) = run_json(
            &app_a,
            Request::builder()
                .uri(uri)
                .header(header::AUTHORIZATION, format!("Bearer {exchange_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::FORBIDDEN, "expected 403 for {uri}");
    }

    // --- V6: Removal on A revokes B and makes B mark A auth_revoked (stops auto-retry) ---
    let (st, _) = run_json(
        &app_a,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/admin/centers/members/{member_b_id_on_a}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_a}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let pass_revoked = run_exchange_pass(&state_b).await;
    assert_eq!(pass_revoked[0]["status"], "auth_revoked");
    assert!(centers::list_active_members(&state_b.store).unwrap().is_empty());

    // --- V6: Restored backup detaches center group & clears members/invites ---
    let backup_dir = root.join("backups");
    let manifest = create_backup(&state_a.store, &backup_dir).unwrap();
    let restored_dir = root.join("restored-a");
    let _report = restore_snapshot(PathBuf::from(&manifest.path).as_path(), &restored_dir).unwrap();
    let restored_store = memobaton_core::store::Store::open(&restored_dir, false).unwrap();
    assert!(centers::get_group(&restored_store).unwrap().is_none());
    assert!(centers::list_members(&restored_store).unwrap().is_empty());
    assert!(centers::list_invites(&restored_store, 10)
        .unwrap()
        .iter()
        .all(|i| i.status != "active"));

    task_a_new.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn stage_1a_idempotent_claim_outage_restart_and_mcp_isolation() {
    let _env_guard = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("extra");
    let dir_a = root.join("hub-a");
    let dir_b = root.join("hub-b");
    let (state_a, app_a, tok_a) = spawn_test_hub(dir_a.clone(), 0);
    let (state_b, _app_b, _tok_b) = spawn_test_hub(dir_b.clone(), 0);

    let (url_a, task_a) = bind_router(app_a.clone(), "127.0.0.1:0").await;
    let port_a: u16 = url_a.rsplit(':').next().unwrap().parse().unwrap();

    // 1. Idempotent claim retry recovery: exact same EncryptedClaimRequest returns identical 200.
    let inv = centers::create_center_invite(&state_a.store, &url_a, "Hub A", None).unwrap();
    let parsed = centers::parse_center_invite_url(&inv.url).unwrap();
    let pending = centers::build_encrypted_claim(&state_b.store, &parsed, "Hub B", vec![]).unwrap();
    let body_json = serde_json::to_string(&pending.request).unwrap();

    let (st1, resp1) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/centers/invite/claim")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body_json.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st1, StatusCode::OK);
    let (st2, resp2) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/centers/invite/claim")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body_json))
            .unwrap(),
    )
    .await;
    assert_eq!(st2, StatusCode::OK);
    assert_eq!(resp1, resp2);
    assert_eq!(centers::list_members(&state_a.store).unwrap().len(), 1);
    let exchange_tok_count: i64 = state_a
        .store
        .with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM tokens WHERE client = 'center-member'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(exchange_tok_count, 1);

    // Different claim_nonce against already-claimed invite fails with 409.
    let pending_diff = centers::build_encrypted_claim(&state_b.store, &parsed, "Hub B", vec![]).unwrap();
    let (st_diff, _) = run_json(
        &app_a,
        Request::builder()
            .method("POST")
            .uri("/api/centers/invite/claim")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_string(&pending_diff.request).unwrap()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_diff, StatusCode::CONFLICT);

    let claim_reply = serde_json::from_value(resp2).unwrap();
    let _ = centers::accept_claim_response(&state_b.store, &parsed, &pending, &claim_reply).unwrap();

    // 2. Temporary outage does NOT reject address; restarting A on same port reconnects automatically.
    task_a.abort();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let pass_down = run_exchange_pass(&state_b).await;
    assert_eq!(pass_down[0]["ok"], false);
    let peer_down = centers::list_members(&state_b.store).unwrap().pop().unwrap();
    assert_eq!(peer_down.consecutive_failures, 1);
    assert!(!peer_down.rejected_addresses.contains(&url_a));

    let (_url_a2, task_a2) = bind_router(app_a.clone(), &format!("127.0.0.1:{port_a}")).await;
    let pass_back = run_exchange_pass(&state_b).await;
    assert_eq!(pass_back[0]["ok"], true);
    let peer_back = centers::list_members(&state_b.store).unwrap().pop().unwrap();
    assert_eq!(peer_back.consecutive_failures, 0);
    task_a2.abort();
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    // 3. Process restart persistence: reopen fresh AppState instances on dir_a and dir_b.
    drop(state_a);
    drop(state_b);
    let (state_a_re, app_a_re, _tok_a_re) = {
        let cfg = ServerConfig {
            data_dir: dir_a.clone(),
            host: "127.0.0.1".into(),
            port: 0,
            require_token: true,
            ..Default::default()
        };
        let st = AppState::new(&cfg).unwrap();
        let app = build_router(Arc::clone(&st));
        (st, app, tok_a)
    };
    let state_b_re = AppState::new(&ServerConfig {
        data_dir: dir_b.clone(),
        host: "127.0.0.1".into(),
        port: 0,
        require_token: true,
        ..Default::default()
    })
    .unwrap();
    let (_url_re, task_re) = bind_router(app_a_re.clone(), &format!("127.0.0.1:{port_a}")).await;
    let pass_re = run_exchange_pass(&state_b_re).await;
    assert_eq!(pass_re[0]["ok"], true);

    // 4. MCP isolation: center:exchange token is rejected on POST /mcp even when agent_access_enabled=true.
    state_a_re
        .store
        .set_kv(memobaton_core::store::KV_AGENT_ACCESS, "true")
        .unwrap();
    let exchange_tok = mint_token();
    state_a_re
        .store
        .create_token_with_sources(
            "mcp-test-exchange",
            &exchange_tok,
            &[CENTER_EXCHANGE_SCOPE],
            "center-member",
            "test",
            "Exch",
            None,
        )
        .unwrap();
    let (mcp_st, _) = run_json(
        &app_a_re,
        Request::builder()
            .method("POST")
            .uri("/mcp")
            .header(header::AUTHORIZATION, format!("Bearer {exchange_tok}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert!(
        mcp_st == StatusCode::FORBIDDEN || mcp_st == StatusCode::UNAUTHORIZED,
        "expected 401/403 on /mcp for center:exchange token, got {mcp_st}"
    );

    task_re.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}
