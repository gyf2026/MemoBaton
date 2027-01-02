use axum::{body::Body, extract::State, http::{header, Request, StatusCode}, routing::{get, post}, Router};
use http_body_util::BodyExt;
use memobaton_core::store::mint_token;
use memobaton_core::updates::{sha256_hex, UpdateEnvelope, UpdateManifest, UpdateTarget};
use memobaton_server::{api::build_router, AppState, ServerConfig};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;
use tower::ServiceExt;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn temp_dir(label: &str) -> PathBuf {
    let mut b = [0u8; 6];
    SystemRandom::new().fill(&mut b).unwrap();
    let d = std::env::temp_dir().join(format!(
        "memobaton-updates-test-{label}-{}-{}",
        std::process::id(),
        hex::encode(b)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn build_zip(files: &[(&str, &str)]) -> Vec<u8> {
    let root = temp_dir("zip");
    let src = root.join("src");
    std::fs::create_dir_all(src.join("assets")).unwrap();
    for (name, content) in files {
        let p = src.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(p, content).unwrap();
    }
    let out = root.join("pack.zip");
    let st = Command::new("zip")
        .arg("-qr")
        .arg(&out)
        .arg(".")
        .current_dir(&src)
        .status()
        .expect("zip required");
    assert!(st.success());
    let bytes = std::fs::read(&out).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    bytes
}

fn make_signed_envelope(kp: &Ed25519KeyPair, manifest: &UpdateManifest) -> Vec<u8> {
    let payload = serde_json::to_string(manifest).unwrap();
    let env = UpdateEnvelope {
        sha256: sha256_hex(payload.as_bytes()),
        signature: Some(hex::encode(kp.sign(payload.as_bytes()).as_ref())),
        payload,
    };
    serde_json::to_vec(&env).unwrap()
}

#[derive(Clone)]
struct MockAssets {
    manifest: Arc<std::sync::Mutex<Vec<u8>>>,
    web_b1: Vec<u8>,
    web_b2: Vec<u8>,
}

async fn run_json(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, val)
}

#[tokio::test]
async fn updates_check_install_and_previous_asset_fallback() {
    let _guard = ENV_LOCK.lock().await;

    let rng = SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let pk_hex = hex::encode(kp.public_key().as_ref());

    let web_b1 = build_zip(&[
        ("index.html", "<html>web-b1</html>"),
        ("assets/old.js", "window.__OLD__=1;"),
        (
            "web-meta.json",
            r#"{"component":"web","release_version":"1.1.0","build":"1.1.0-b1"}"#,
        ),
    ]);
    let web_b2 = build_zip(&[
        ("index.html", "<html>web-b2</html>"),
        ("assets/new.js", "window.__NEW__=2;"),
        (
            "web-meta.json",
            r#"{"component":"web","release_version":"1.1.0","build":"1.1.0-b2"}"#,
        ),
    ]);

    let make_manifest = |build: &str, file: &str, zip: &[u8]| {
        let mut targets = BTreeMap::new();
        targets.insert(
            "web".into(),
            UpdateTarget {
                version: "1.1.0".into(),
                host_release: Some("1.1.0".into()),
                build: Some(build.into()),
                version_code: None,
                file: file.into(),
                sha256: sha256_hex(zip),
                size_bytes: zip.len() as u64,
                requires_restart: false,
                delta: None,
            },
        );
        UpdateManifest {
            schema: 1,
            release_version: "1.1.0".into(),
            tag: "v1.1.0".into(),
            published_at: "2027-01-01T00:00:00Z".into(),
            notes: None,
            targets,
        }
    };

    let mock_state = MockAssets {
        manifest: Arc::new(std::sync::Mutex::new(make_signed_envelope(
            &kp,
            &make_manifest("1.1.0-b1", "memobaton-web-1.1.0-b1.zip", &web_b1),
        ))),
        web_b1: web_b1.clone(),
        web_b2: web_b2.clone(),
    };

    let mock_router = Router::new()
        .route(
            "/update-manifest.json",
            get(|State(st): State<MockAssets>| async move {
                st.manifest.lock().unwrap().clone()
            }),
        )
        .route(
            "/memobaton-web-1.1.0-b1.zip",
            get(|State(st): State<MockAssets>| async move { st.web_b1.clone() }),
        )
        .route(
            "/memobaton-web-1.1.0-b2.zip",
            get(|State(st): State<MockAssets>| async move { st.web_b2.clone() }),
        )
        .with_state(mock_state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        axum::serve(listener, mock_router).await.unwrap();
    });

    std::env::set_var("MEMOBATON_UPDATE_ALLOW_LOOPBACK", "1");
    std::env::set_var("MEMOBATON_UPDATE_PUBLIC_KEY", &pk_hex);
    std::env::set_var(
        "MEMOBATON_UPDATE_MANIFEST_URL",
        format!("http://{mock_addr}/update-manifest.json"),
    );
    std::env::set_var("MEMOBATON_UPDATE_ASSET_BASE_URL", format!("http://{mock_addr}"));

    let root = temp_dir("srv");
    let data_dir = root.join("data");
    let builtin_web = root.join("web");
    std::fs::create_dir_all(&builtin_web).unwrap();
    std::fs::write(builtin_web.join("index.html"), "<html>builtin</html>").unwrap();

    let cfg = ServerConfig {
        data_dir,
        require_token: true,
        web_dir: Some(builtin_web),
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let owner_tok = mint_token();
    state
        .store
        .create_token_with_sources("owner", &owner_tok, &["owner"], "cli", "test", "Owner", None)
        .unwrap();
    let agent_tok = mint_token();
    state
        .store
        .create_token_with_sources("agent", &agent_tok, &["project:read"], "cli", "test", "Agent", None)
        .unwrap();
    let app = build_router(state);

    // Non-owner must be forbidden.
    let (st, _) = run_json(
        &app,
        Request::builder()
            .uri("/api/admin/updates/status")
            .header(header::AUTHORIZATION, format!("Bearer {agent_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // Status exposes release_version 1.1.0.
    let (st, val) = run_json(
        &app,
        Request::builder()
            .uri("/api/admin/updates/status")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(val["release_version"], "1.1.0");

    // Check discovers web b1.
    let (st, val) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/updates/check")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(val["available"][0]["target"], "web");
    assert_eq!(val["available"][0]["build"], "1.1.0-b1");

    // Install web b1.
    let (st, val) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/updates/install")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"target":"web"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(val["status"], "ready_to_reload");
    assert_eq!(val["requires_restart"], false);

    // Upgrade to b2 and confirm previous hashed asset still serves.
    *mock_state.manifest.lock().unwrap() = make_signed_envelope(
        &kp,
        &make_manifest("1.1.0-b2", "memobaton-web-1.1.0-b2.zip", &web_b2),
    );
    let (st, _) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/updates/check")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/updates/install")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"target":"web"}"#))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let html = String::from_utf8(
        resp.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
    .unwrap();
    assert!(html.contains("web-b2"));

    let old_asset = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/assets/old.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(old_asset.status(), StatusCode::OK);
    let old_js = String::from_utf8(
        old_asset.into_body().collect().await.unwrap().to_bytes().to_vec(),
    )
    .unwrap();
    assert!(old_js.contains("__OLD__"));

    // Tampered manifest must fail check.
    *mock_state.manifest.lock().unwrap() = b"{invalid}".to_vec();
    let (st, val) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/updates/check")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_GATEWAY);
    assert!(val["error"].as_str().unwrap_or("").contains("无效") || val["code"] == "update_verify_failed");

    std::env::remove_var("MEMOBATON_UPDATE_ALLOW_LOOPBACK");
    std::env::remove_var("MEMOBATON_UPDATE_PUBLIC_KEY");
    std::env::remove_var("MEMOBATON_UPDATE_MANIFEST_URL");
    std::env::remove_var("MEMOBATON_UPDATE_ASSET_BASE_URL");
    server_task.abort();
    let _ = std::fs::remove_dir_all(&root);
}

#[derive(Clone)]
struct MockDesktopState {
    payload: Arc<std::sync::Mutex<Value>>,
    check_hits: Arc<AtomicUsize>,
    manifest_hits: Arc<AtomicUsize>,
}

fn current_desktop_target_key() -> &'static str {
    if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "macos-arm64"
        } else {
            "macos-x64"
        }
    } else if cfg!(target_os = "windows") {
        "windows-x64"
    } else {
        "linux-x86_64"
    }
}

struct EnvCleanup(&'static [&'static str]);

impl Drop for EnvCleanup {
    fn drop(&mut self) {
        for key in self.0 {
            std::env::remove_var(key);
        }
    }
}

#[tokio::test]
async fn desktop_managed_check_and_status_stay_consistent() {
    let _guard = ENV_LOCK.lock().await;
    let _cleanup = EnvCleanup(&[
        "MEMOBATON_UPDATE_ALLOW_LOOPBACK",
        "MEMOBATON_UPDATE_PUBLIC_KEY",
        "MEMOBATON_UPDATE_MANIFEST_URL",
        "MEMOBATON_DESKTOP_CONTROL_URL",
        "MEMOBATON_DESKTOP_CONTROL_TOKEN_FILE",
    ]);

    let mock_state = MockDesktopState {
        payload: Arc::new(std::sync::Mutex::new(json!({}))),
        check_hits: Arc::new(AtomicUsize::new(0)),
        manifest_hits: Arc::new(AtomicUsize::new(0)),
    };
    let mock_router = Router::new()
        .route(
            "/control/update/status",
            get(|State(st): State<MockDesktopState>| async move {
                axum::Json(st.payload.lock().unwrap().clone())
            }),
        )
        .route(
            "/control/update/check",
            post(|State(st): State<MockDesktopState>| async move {
                st.check_hits.fetch_add(1, Ordering::SeqCst);
                axum::Json(st.payload.lock().unwrap().clone())
            }),
        )
        .route(
            "/trap-manifest.json",
            get(|State(st): State<MockDesktopState>| async move {
                st.manifest_hits.fetch_add(1, Ordering::SeqCst);
                StatusCode::INTERNAL_SERVER_ERROR
            }),
        )
        .with_state(mock_state.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        axum::serve(listener, mock_router).await.unwrap();
    });

    let root = temp_dir("desktop-managed");
    let data_dir = root.join("data");
    let builtin_web = root.join("web");
    std::fs::create_dir_all(&builtin_web).unwrap();
    std::fs::write(builtin_web.join("index.html"), "<html>builtin</html>").unwrap();
    std::fs::write(
        builtin_web.join("web-meta.json"),
        r#"{"component":"web","release_version":"1.1.0","build":"1.1.0-b1"}"#,
    )
    .unwrap();
    let token_file = root.join("control.token");
    std::fs::write(&token_file, "test-control-token").unwrap();

    std::env::set_var("MEMOBATON_UPDATE_ALLOW_LOOPBACK", "1");
    std::env::set_var("MEMOBATON_UPDATE_PUBLIC_KEY", "0".repeat(64));
    std::env::set_var(
        "MEMOBATON_UPDATE_MANIFEST_URL",
        format!("http://{mock_addr}/trap-manifest.json"),
    );
    std::env::set_var(
        "MEMOBATON_DESKTOP_CONTROL_URL",
        format!("http://{mock_addr}"),
    );
    std::env::set_var("MEMOBATON_DESKTOP_CONTROL_TOKEN_FILE", &token_file);

    let cfg = ServerConfig {
        data_dir,
        require_token: true,
        web_dir: Some(builtin_web),
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let owner_tok = mint_token();
    state
        .store
        .create_token_with_sources("owner", &owner_tok, &["owner"], "cli", "test", "Owner", None)
        .unwrap();
    let app = build_router(Arc::clone(&state));

    let target_key = current_desktop_target_key();
    let mut targets_101 = BTreeMap::new();
    targets_101.insert(
        target_key.to_string(),
        UpdateTarget {
            version: "1.1.1".into(),
            host_release: None,
            build: None,
            version_code: None,
            file: format!("memobaton-{target_key}-1.1.1.zip"),
            sha256: "a".repeat(64),
            size_bytes: 100_000,
            requires_restart: true,
            delta: None,
        },
    );
    let manifest_101 = UpdateManifest {
        schema: 1,
        release_version: "1.1.1".into(),
        tag: "v1.1.1".into(),
        published_at: "2027-01-02T00:00:00Z".into(),
        notes: None,
        targets: targets_101,
    };

    // Case A: desktop reports available 1.1.1 WITH manifest.
    *mock_state.payload.lock().unwrap() = json!({
        "status": "available",
        "current_version": "1.1.0",
        "available_version": "1.1.1",
        "available_tag": "v1.1.1",
        "size_bytes": 100_000,
        "download_bytes": 100_000,
        "using_delta": false,
        "waiting_recording_stop": false,
        "configured": true,
        "manifest": manifest_101,
    });
    let (st, chk) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/updates/check")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(chk["status"], "idle");
    assert_eq!(chk["available"][0]["target"], "desktop");
    assert_eq!(chk["available"][0]["version"], "1.1.1");
    assert_eq!(chk["latest_version"], "1.1.1");
    assert!(chk["desktop_update"].get("manifest").is_none());

    let (st, status_val) = run_json(
        &app,
        Request::builder()
            .uri("/api/admin/updates/status")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_val["status"], "idle");
    assert_eq!(status_val["available"][0]["target"], "desktop");
    assert_eq!(status_val["available"][0]["version"], "1.1.1");
    assert_eq!(status_val["latest_version"], "1.1.1");
    assert!(status_val["desktop_update"].get("manifest").is_none());
    assert_eq!(mock_state.check_hits.load(Ordering::SeqCst), 1);
    assert_eq!(mock_state.manifest_hits.load(Ordering::SeqCst), 0);

    // Case B: desktop reports available 1.1.1 WITHOUT manifest (minimal host/mock).
    state.update_state.lock().await.manifest = None;
    *mock_state.payload.lock().unwrap() = json!({
        "status": "available",
        "current_version": "1.1.0",
        "available_version": "1.1.1",
        "available_tag": "v1.1.1",
        "size_bytes": 100_000,
        "download_bytes": 10_000,
        "using_delta": true,
        "waiting_recording_stop": false,
        "configured": true,
    });
    let (st, chk) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/updates/check")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(chk["status"], "idle");
    assert_eq!(chk["available"][0]["target"], "desktop");
    assert_eq!(chk["available"][0]["version"], "1.1.1");
    assert_eq!(chk["available"][0]["download_bytes"], 10_000);
    assert_eq!(chk["available"][0]["has_delta"], true);

    let (st, status_val) = run_json(
        &app,
        Request::builder()
            .uri("/api/admin/updates/status")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_val["status"], "idle");
    assert_eq!(status_val["available"][0]["target"], "desktop");
    assert_eq!(status_val["available"][0]["version"], "1.1.1");
    assert_eq!(mock_state.manifest_hits.load(Ordering::SeqCst), 0);

    // Case C: desktop reports up_to_date WITH manifest containing newer web build.
    let mut targets_web = BTreeMap::new();
    targets_web.insert(
        "web".to_string(),
        UpdateTarget {
            version: "1.1.0".into(),
            host_release: Some("1.1.0".into()),
            build: Some("1.1.0-b9".into()),
            version_code: None,
            file: "memobaton-web-1.1.0-b9.zip".into(),
            sha256: "b".repeat(64),
            size_bytes: 50_000,
            requires_restart: false,
            delta: None,
        },
    );
    let manifest_web = UpdateManifest {
        schema: 1,
        release_version: "1.1.0".into(),
        tag: "v1.1.0".into(),
        published_at: "2027-01-02T00:00:00Z".into(),
        notes: None,
        targets: targets_web,
    };
    *mock_state.payload.lock().unwrap() = json!({
        "status": "up_to_date",
        "current_version": "1.1.0",
        "using_delta": false,
        "waiting_recording_stop": false,
        "configured": true,
        "manifest": manifest_web,
    });
    let (st, chk) = run_json(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/updates/check")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .header("X-MemoBaton-Admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(chk["status"], "idle");
    assert_eq!(chk["available"][0]["target"], "web");
    assert_eq!(chk["available"][0]["build"], "1.1.0-b9");

    let (st, status_val) = run_json(
        &app,
        Request::builder()
            .uri("/api/admin/updates/status")
            .header(header::AUTHORIZATION, format!("Bearer {owner_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(status_val["status"], "idle");
    assert_eq!(status_val["available"][0]["target"], "web");
    assert_eq!(status_val["available"][0]["build"], "1.1.0-b9");
    assert_eq!(mock_state.check_hits.load(Ordering::SeqCst), 3);
    assert_eq!(mock_state.manifest_hits.load(Ordering::SeqCst), 0);

    server_task.abort();
    let _ = std::fs::remove_dir_all(&root);
}
