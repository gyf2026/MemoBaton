//! Integration tests for Milestone 3A:
//! 1. Resource pack real HTTP streaming downloader (`Range`/`206` resume, `200 OK` fallback,
//!    `416` reset, corrupted SHA-256 preserving `previous`, SSRF/URL validation, admin route).
//! 2. Recording audio playback (`GET /api/recordings/{id}/audio` full + `Range` + `416`,
//!    fail-closed auth, path-traversal containment) and linked deletion (`DELETE /api/recordings/{id}`
//!    with `delete:own` vs `admin` + `delete:any`, missing file graceful cleanup, audit log).

use axum::{
    body::Body,
    extract::Path,
    http::{header, HeaderMap, HeaderValue, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use chrono::Utc;
use http_body_util::BodyExt;
use memobaton_core::audio::encode_wav;
use memobaton_core::resources::{
    self, add_trusted_key, default_trial_load, download_and_install_resource_pack,
    generate_ed25519_keypair, install_resource_pack, resources_root, sha256_hex, sign_manifest,
    validate_download_url, CheckOptions, DownloadOptions, ResourceError, ResourceManifest,
    ResourceSource, ENV_ALLOW_LOOPBACK_DOWNLOAD,
};
use memobaton_core::store::{mint_token, to_iso, SaveRecordingOutcome};
use memobaton_server::{api::build_router, AppState, ServerConfig};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tower::ServiceExt;

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "memophin-{prefix}-{}",
            memobaton_core::store::generate_uuid_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_app(dir: &TempDirGuard, require_token: bool) -> (Arc<AppState>, Router, String) {
    let cfg = ServerConfig {
        data_dir: dir.path().to_path_buf(),
        host: "127.0.0.1".into(),
        port: 0,
        require_token,
        read_only_db: false,
        ..Default::default()
    };
    let state = AppState::new(&cfg).unwrap();
    let owner_token = mint_token();
    state
        .store
        .create_token_with_sources("owner", &owner_token, &["owner"], "cli", "test", "Owner", None)
        .unwrap();
    let app = build_router(state.clone());
    (state, app, owner_token)
}

async fn send_req(app: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, body)
}

async fn spawn_mock_resource_server(payload: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
    let data = Arc::new(payload);
    let router = Router::new().route(
        "/packs/{name}",
        get(move |Path(name): Path<String>, headers: HeaderMap| {
            let data = data.clone();
            async move {
                let total = data.len();
                match name.as_str() {
                    "full.bin" => {
                        let mut resp = (StatusCode::OK, (*data).clone()).into_response();
                        resp.headers_mut()
                            .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                        resp
                    }
                    "range.bin" => {
                        if let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        {
                            if let Some(start_s) =
                                range.strip_prefix("bytes=").and_then(|s| s.strip_suffix('-'))
                            {
                                if let Ok(start) = start_s.parse::<usize>() {
                                    if start >= total {
                                        let mut resp =
                                            StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                                        resp.headers_mut().insert(
                                            header::CONTENT_RANGE,
                                            HeaderValue::from_str(&format!("bytes */{total}"))
                                                .unwrap(),
                                        );
                                        return resp;
                                    }
                                    let slice = data[start..].to_vec();
                                    let mut resp =
                                        (StatusCode::PARTIAL_CONTENT, slice).into_response();
                                    resp.headers_mut().insert(
                                        header::CONTENT_RANGE,
                                        HeaderValue::from_str(&format!(
                                            "bytes {start}-{}/{total}",
                                            total - 1
                                        ))
                                        .unwrap(),
                                    );
                                    return resp;
                                }
                            }
                        }
                        (StatusCode::OK, (*data).clone()).into_response()
                    }
                    "no-range.bin" => (StatusCode::OK, (*data).clone()).into_response(),
                    "corrupt.bin" => {
                        let mut bad = (*data).clone();
                        if !bad.is_empty() {
                            bad[0] ^= 0xff;
                        }
                        (StatusCode::OK, bad).into_response()
                    }
                    "range-416.bin" => StatusCode::RANGE_NOT_SATISFIABLE.into_response(),
                    _ => Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Body::empty())
                        .unwrap(),
                }
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), handle)
}

fn signed_manifest(
    id: &str,
    version: &str,
    payload: &[u8],
    key_id: &str,
    pkcs8: &[u8],
) -> ResourceManifest {
    let mut m = ResourceManifest {
        id: id.into(),
        version: version.into(),
        kind: "dict".into(),
        engine: "dict".into(),
        platform: "any".into(),
        arch: "any".into(),
        sha256: sha256_hex(payload),
        size_bytes: payload.len() as u64,
        min_free_bytes: None,
        key_id: key_id.into(),
        signature: String::new(),
        model_signature: format!("dict:{id}@{version}"),
        entry_file: "model.bin".into(),
    };
    m.signature = sign_manifest(&m, pkcs8).unwrap();
    m
}

#[tokio::test]
async fn url_validation_blocks_ssrf_schemes_and_unopted_loopback() {
    assert!(validate_download_url("file:///etc/passwd", true).is_err());
    assert!(validate_download_url("ftp://example.com/model.bin", false).is_err());
    assert!(validate_download_url("https://user:pass@example.com/model.bin", false).is_err());
    assert!(validate_download_url("http://example.com/model.bin", false).is_err());
    assert!(validate_download_url("http://127.0.0.1:8080/model.bin", false).is_err());
    assert!(validate_download_url("https://127.0.0.1:8443/model.bin", false).is_err());
    assert!(validate_download_url("https://localhost/model.bin", false).is_err());
    assert!(validate_download_url("https://10.0.0.5/model.bin", true).is_err());
    assert!(validate_download_url("https://192.168.1.10/model.bin", true).is_err());
    assert!(validate_download_url("https://172.16.0.9/model.bin", true).is_err());
    assert!(validate_download_url("https://169.254.169.254/latest/meta-data", true).is_err());
    assert!(validate_download_url("https://metadata.google.internal/x", true).is_err());
    assert!(validate_download_url("https://metadata.google.internal./x", true).is_err());
    assert!(validate_download_url("https://localhost./model.bin", false).is_err());
    assert!(validate_download_url("https://0.1.2.3/model.bin", true).is_err());
    assert!(validate_download_url("https://100.64.0.1/model.bin", true).is_err());
    assert!(validate_download_url("https://[::ffff:169.254.169.254]/x", true).is_err());
    assert!(validate_download_url("https://[64:ff9b::169.254.169.254]/x", true).is_err());
    assert!(validate_download_url("https://[2001:0000::1]/x", true).is_err());
    assert!(validate_download_url("https://[2002:0a00:0001::1]/x", true).is_err());

    assert!(validate_download_url("https://models.example.com/pack.bin", false).is_ok());
    assert!(validate_download_url("http://127.0.0.1:8080/pack.bin", true).is_ok());
}

#[tokio::test]
async fn resource_http_downloader_full_resume_fallback_and_corrupt_rejection() {
    let dir = TempDirGuard::new("res-dl");
    let (state, app, owner_token) = make_app(&dir, true);
    let (pkcs8, pub_hex) = generate_ed25519_keypair().unwrap();
    add_trusted_key(&state.store, "release-key-1", &pub_hex, "test").unwrap();

    let payload_v1 = b"memophin-pack-v1-initial-content".repeat(20);
    let payload_v2 = b"memophin-pack-v2-streamed-payload-0123456789".repeat(50);
    let (base_url, server_handle) = spawn_mock_resource_server(payload_v2.clone()).await;

    // 1. Seed v1 as active so we can verify rollback/preservation on failures.
    let m1 = signed_manifest("dict.demo", "1.0.0", &payload_v1, "release-key-1", &pkcs8);
    install_resource_pack(
        &state.store,
        &m1,
        ResourceSource::SingleFile(&payload_v1),
        &CheckOptions::strict(),
        default_trial_load,
    )
    .unwrap();

    let dl_opts = DownloadOptions {
        allow_loopback: true,
        max_bytes: 1024 * 1024,
        timeout_secs: 10,
        check_opts: CheckOptions::strict(),
    };

    // 2. Corrupted SHA-256 must fail, remove `.part`, and preserve v1 as active.
    let m2 = signed_manifest("dict.demo", "2.0.0", &payload_v2, "release-key-1", &pkcs8);
    let corrupt_err = download_and_install_resource_pack(
        &state.store,
        &m2,
        &format!("{base_url}/packs/corrupt.bin"),
        &dl_opts,
        default_trial_load,
    )
    .await
    .unwrap_err();
    assert!(matches!(corrupt_err, ResourceError::Rejected(_)));
    let part_path = resources_root(&state.store)
        .join("staging")
        .join("downloads")
        .join("dict.demo-2.0.0.part");
    assert!(!part_path.exists(), "corrupted .part must be removed");
    let report = resources::list_resources(&state.store).unwrap();
    let ptr = report.pointers.iter().find(|p| p.id == "dict.demo").unwrap();
    assert_eq!(ptr.active_version.as_deref(), Some("1.0.0"));

    // 3. Interrupted `.part` resume via Range / 206 Partial Content.
    std::fs::create_dir_all(part_path.parent().unwrap()).unwrap();
    let split = 512usize;
    std::fs::write(&part_path, &payload_v2[..split]).unwrap();
    let resumed = download_and_install_resource_pack(
        &state.store,
        &m2,
        &format!("{base_url}/packs/range.bin"),
        &dl_opts,
        default_trial_load,
    )
    .await
    .unwrap();
    assert!(resumed.ok);
    assert_eq!(resumed.resumed_from_bytes, split as u64);
    assert_eq!(resumed.downloaded_bytes, (payload_v2.len() - split) as u64);
    assert_eq!(resumed.total_bytes, payload_v2.len() as u64);
    assert!(!resumed.fallback_reset);
    assert_eq!(resumed.active_version.as_deref(), Some("2.0.0"));
    assert_eq!(resumed.previous_version.as_deref(), Some("1.0.0"));
    assert!(!part_path.exists());
    let installed_bytes =
        std::fs::read(PathBuf::from(&resumed.install_path).join("model.bin")).unwrap();
    assert_eq!(installed_bytes, payload_v2);

    // 4. 200 OK fallback reset when `.part` exists and server ignores Range.
    let m3 = signed_manifest("dict.demo", "3.0.0", &payload_v2, "release-key-1", &pkcs8);
    let part_v3 = resources_root(&state.store)
        .join("staging")
        .join("downloads")
        .join("dict.demo-3.0.0.part");
    std::fs::write(&part_v3, b"stale-partial-bytes-that-must-be-reset").unwrap();
    let fallback = download_and_install_resource_pack(
        &state.store,
        &m3,
        &format!("{base_url}/packs/no-range.bin"),
        &dl_opts,
        default_trial_load,
    )
    .await
    .unwrap();
    assert!(fallback.fallback_reset);
    assert_eq!(fallback.resumed_from_bytes, 0);
    assert_eq!(fallback.downloaded_bytes, payload_v2.len() as u64);
    assert_eq!(fallback.active_version.as_deref(), Some("3.0.0"));
    assert_eq!(fallback.previous_version.as_deref(), Some("2.0.0"));

    // 5. 416 Range Not Satisfiable cleans up `.part` and preserves v3.
    let m4 = signed_manifest("dict.demo", "4.0.0", &payload_v2, "release-key-1", &pkcs8);
    let part_v4 = resources_root(&state.store)
        .join("staging")
        .join("downloads")
        .join("dict.demo-4.0.0.part");
    std::fs::write(&part_v4, &payload_v2[..64]).unwrap();
    let err_416 = download_and_install_resource_pack(
        &state.store,
        &m4,
        &format!("{base_url}/packs/range-416.bin"),
        &dl_opts,
        default_trial_load,
    )
    .await
    .unwrap_err();
    assert!(matches!(err_416, ResourceError::InvalidInput(_)));
    assert!(!part_v4.exists(), ".part must be reset on 416");
    let report = resources::list_resources(&state.store).unwrap();
    let ptr = report.pointers.iter().find(|p| p.id == "dict.demo").unwrap();
    assert_eq!(ptr.active_version.as_deref(), Some("3.0.0"));

    // 6. Admin route POST /api/admin/resources/download enforces admin auth + env opt-in for loopback.
    let reader_tok = mint_token();
    state
        .store
        .create_token_with_sources("reader", &reader_tok, &["transcript:read"], "cli", "test", "Reader", None)
        .unwrap();
    let req_body = json!({
        "manifest": m4,
        "url": format!("{base_url}/packs/full.bin"),
    })
    .to_string();

    let (st_forbid, _, _) = send_req(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/resources/download")
            .header(header::AUTHORIZATION, format!("Bearer {reader_tok}"))
            .header("x-memophin-admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(req_body.clone()))
            .unwrap(),
    )
    .await;
    assert_eq!(st_forbid, StatusCode::FORBIDDEN);

    std::env::set_var(ENV_ALLOW_LOOPBACK_DOWNLOAD, "1");
    let (st_ok, _, body_ok) = send_req(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/admin/resources/download")
            .header(header::AUTHORIZATION, format!("Bearer {owner_token}"))
            .header("x-memophin-admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(req_body))
            .unwrap(),
    )
    .await;
    std::env::remove_var(ENV_ALLOW_LOOPBACK_DOWNLOAD);
    assert_eq!(st_ok, StatusCode::OK, "{}", String::from_utf8_lossy(&body_ok));
    let json_ok: Value = serde_json::from_slice(&body_ok).unwrap();
    assert_eq!(json_ok["ok"], true);
    assert_eq!(json_ok["active_version"], "4.0.0");

    // 7. Max download byte cap & insufficient space precheck reject before swapping.
    let capped_opts = DownloadOptions {
        allow_loopback: true,
        max_bytes: 16,
        timeout_secs: 10,
        check_opts: CheckOptions::strict(),
    };
    let cap_err = download_and_install_resource_pack(
        &state.store,
        &m4,
        &format!("{base_url}/packs/full.bin"),
        &capped_opts,
        default_trial_load,
    )
    .await
    .unwrap_err();
    assert!(matches!(cap_err, ResourceError::InvalidInput(_)));

    let low_disk_opts = DownloadOptions {
        allow_loopback: true,
        max_bytes: 1024 * 1024,
        timeout_secs: 10,
        check_opts: CheckOptions {
            available_bytes: Some(10),
            ..CheckOptions::strict()
        },
    };
    let disk_err = download_and_install_resource_pack(
        &state.store,
        &m4,
        &format!("{base_url}/packs/full.bin"),
        &low_disk_opts,
        default_trial_load,
    )
    .await
    .unwrap_err();
    assert!(matches!(disk_err, ResourceError::Rejected(_)));

    server_handle.abort();
}

#[tokio::test]
async fn recording_audio_range_auth_traversal_and_linked_delete() {
    let dir = TempDirGuard::new("rec-audio");
    let (state, app, owner_token) = make_app(&dir, true);

    // Prepare two recordings owned by different sources.
    let pcm_a: Vec<u8> = (0..1600u16).flat_map(|i| (i as i16).to_le_bytes()).collect();
    let wav_a = encode_wav(&pcm_a);
    let wav_a_name = "rec_a.wav";
    let wav_a_path = state.store.audio_dir.join(wav_a_name);
    std::fs::write(&wav_a_path, &wav_a).unwrap();

    let SaveRecordingOutcome::Saved { audio_id: id_a } = state
        .store
        .commit_recording("src-a", "000000000000000000000001", "dig-a", wav_a_name, Utc::now(), &pcm_a)
        .unwrap()
    else {
        panic!("expected saved audio_id");
    };
    let seg_id_a = insert_linked_segment(&state.store, "src-a", id_a, "录音A测试文本");
    assert!(seg_id_a > 0);

    let wav_b_name = "rec_b.wav";
    let wav_b_path = state.store.audio_dir.join(wav_b_name);
    std::fs::write(&wav_b_path, encode_wav(&pcm_a)).unwrap();
    let SaveRecordingOutcome::Saved { audio_id: id_b } = state
        .store
        .commit_recording("src-b", "000000000000000000000002", "dig-b", wav_b_name, Utc::now(), &pcm_a)
        .unwrap()
    else {
        panic!("expected saved audio_id");
    };
    insert_linked_segment(&state.store, "src-b", id_b, "录音B保密文本");

    // Path-traversal recording pointing outside audio_dir.
    let secret_outside = dir.path().join("outside-secret.wav");
    std::fs::write(&secret_outside, b"TOP-SECRET-BYTES").unwrap();
    let SaveRecordingOutcome::Saved { audio_id: id_trav } = state
        .store
        .commit_recording("src-a", "000000000000000000000003", "dig-t", "../outside-secret.wav", Utc::now(), &pcm_a)
        .unwrap()
    else {
        panic!("expected saved audio_id");
    };

    // Tokens:
    let no_transcript_tok = mint_token();
    state
        .store
        .create_token_with_sources("sys-only", &no_transcript_tok, &["system:read"], "cli", "test", "SysOnly", None)
        .unwrap();

    let src_a_reader_tok = mint_token();
    state
        .store
        .create_token_with_sources(
            "src-a",
            &src_a_reader_tok,
            &["transcript:read", "memory:cross_source", "delete:own"],
            "cli",
            "test",
            "SrcA",
            Some(vec!["src-a".into()]),
        )
        .unwrap();

    let admin_no_del_any_tok = mint_token();
    state
        .store
        .create_token_with_sources("admin-limited", &admin_no_del_any_tok, &["admin"], "cli", "test", "AdminLimited", None)
        .unwrap();

    let admin_del_any_tok = mint_token();
    state
        .store
        .create_token_with_sources(
            "admin-full",
            &admin_del_any_tok,
            &["admin", "delete:any"],
            "cli",
            "test",
            "AdminFull",
            None,
        )
        .unwrap();

    // 1. Full GET /api/recordings/{id}/audio (200 OK).
    let (st, hdrs, body) = send_req(
        &app,
        Request::builder()
            .uri(format!("/api/recordings/{id_a}/audio"))
            .header(header::AUTHORIZATION, format!("Bearer {owner_token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(hdrs.get(header::CONTENT_TYPE).unwrap(), "audio/wav");
    assert_eq!(hdrs.get(header::ACCEPT_RANGES).unwrap(), "bytes");
    assert_eq!(body, wav_a);

    // 2. Range GET (206 Partial Content).
    let (st, hdrs, body) = send_req(
        &app,
        Request::builder()
            .uri(format!("/api/recordings/{id_a}/audio"))
            .header(header::AUTHORIZATION, format!("Bearer {owner_token}"))
            .header(header::RANGE, "bytes=0-43")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        hdrs.get(header::CONTENT_RANGE).unwrap().to_str().unwrap(),
        format!("bytes 0-43/{}", wav_a.len())
    );
    assert_eq!(body, &wav_a[..44]);

    // 3. Suffix range and invalid range (416).
    let (st, hdrs, body) = send_req(
        &app,
        Request::builder()
            .uri(format!("/api/recordings/{id_a}/audio"))
            .header(header::AUTHORIZATION, format!("Bearer {owner_token}"))
            .header(header::RANGE, "bytes=-100")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body.len(), 100);
    assert_eq!(body, &wav_a[wav_a.len() - 100..]);
    assert!(hdrs.get(header::CONTENT_RANGE).is_some());

    let (st, hdrs, _) = send_req(
        &app,
        Request::builder()
            .uri(format!("/api/recordings/{id_a}/audio"))
            .header(header::AUTHORIZATION, format!("Bearer {owner_token}"))
            .header(header::RANGE, "bytes=999999-")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        hdrs.get(header::CONTENT_RANGE).unwrap().to_str().unwrap(),
        format!("bytes */{}", wav_a.len())
    );
    assert_eq!(hdrs.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(hdrs.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");

    // 4. Explicit transcript access is text only, including on the granted source.
    let (status, _, text) = send_req(&app, Request::get(format!("/api/segments?audio_id={id_a}"))
        .header(header::AUTHORIZATION, format!("Bearer {src_a_reader_tok}"))
        .body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8(text.to_vec()).unwrap().contains("录音A测试文本"));
    let (status, _, _) = send_req(&app, Request::get(format!("/api/recordings/{id_a}/audio"))
        .header(header::AUTHORIZATION, format!("Bearer {src_a_reader_tok}"))
        .header(header::RANGE, "bytes=0-43")
        .body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Legacy `admin` token is unified with owner and may access audio.
    let (status, _, _) = send_req(&app, Request::get(format!("/api/recordings/{id_a}/audio"))
        .header(header::AUTHORIZATION, format!("Bearer {admin_no_del_any_tok}"))
        .header(header::RANGE, "bytes=0-43")
        .body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    let (st, _, _) = send_req(
        &app,
        Request::builder()
            .uri(format!("/api/recordings/{id_a}/audio"))
            .header(header::AUTHORIZATION, format!("Bearer {no_transcript_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    let (st_cross, _, _) = send_req(
        &app,
        Request::builder()
            .uri(format!("/api/recordings/{id_b}/audio"))
            .header(header::AUTHORIZATION, format!("Bearer {src_a_reader_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_cross, StatusCode::FORBIDDEN);

    // 5. Path-traversal blocked on both GET and DELETE (secret file survives!).
    let (st_trav, _, _) = send_req(
        &app,
        Request::builder()
            .uri(format!("/api/recordings/{id_trav}/audio"))
            .header(header::AUTHORIZATION, format!("Bearer {owner_token}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_trav, StatusCode::NOT_FOUND);

    let (st_trav_del, _, _) = send_req(
        &app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/recordings/{id_trav}"))
            .header(header::AUTHORIZATION, format!("Bearer {owner_token}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_trav_del, StatusCode::OK);
    assert!(secret_outside.exists(), "traversal delete must NEVER unlink outside audio_dir");

    // 6. Cross-source delete denied without leaking existence:
    // - `delete:own` on another source -> 404 not_found
    // - `admin` without `delete:any` -> 403 permission_denied
    // - `project:alpha` + `delete:own` -> 403 permission_denied (before lookup)
    // - legacy/seeded `admin` + `delete:any` bounded to `team-a` -> 404 on `src-b`
    let (st, _, _) = send_req(
        &app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/recordings/{id_b}"))
            .header(header::AUTHORIZATION, format!("Bearer {src_a_reader_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(wav_b_path.exists());

    let project_del_tok = mint_token();
    state
        .store
        .create_token_with_sources(
            "proj-alpha-caller",
            &project_del_tok,
            &["project:alpha", "delete:own"],
            "cli",
            "test",
            "ProjAlpha",
            None,
        )
        .unwrap();
    let (st_proj_del, _, _) = send_req(
        &app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/recordings/{id_a}"))
            .header(header::AUTHORIZATION, format!("Bearer {project_del_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st_proj_del, StatusCode::FORBIDDEN);
    assert!(wav_a_path.exists());

    // Defense-in-depth: even if a DB row combines `admin` + `delete:any` with `token_sources = ['team-a']`,
    // `DELETE /api/recordings/{id}` still enforces `allowed_sources` and returns 404 for `src-b`.
    let bounded_admin_tok = mint_token();
    let bounded_hash = {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(bounded_admin_tok.as_bytes());
        hex::encode(h.finalize())
    };
    state
        .store
        .with_conn(|conn| {
            let now = to_iso(Utc::now());
            let sql = format!(
                "INSERT INTO tokens(name, hash, scopes, client, via, created_at, display_name)
                 VALUES ('bounded-admin', '{bounded_hash}', '[\"admin\",\"delete:any\"]', 'cli', 'test', '{now}', 'BoundedAdmin')"
            );
            conn.execute(&sql, [])?;
            let kv_sql = format!(
                "INSERT INTO app_kv(key, value, updated_at) VALUES ('token.sources.bounded-admin', '[\"team-a\"]', '{now}')"
            );
            conn.execute(&kv_sql, [])?;
            Ok(())
        })
        .unwrap();
    let (st_bounded, _, _) = send_req(
        &app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/recordings/{id_b}"))
            .header(header::AUTHORIZATION, format!("Bearer {bounded_admin_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    // Defense-in-depth: even if a DB row combines `admin` + `delete:any` with `token.sources.*`,
    // `principal_snapshot` fails closed (401) before `delete_recording` (which also guards `policy.allows_source` -> 404).
    assert_eq!(st_bounded, StatusCode::UNAUTHORIZED);
    assert!(wav_b_path.exists());
    assert!(state.store.get_recording(id_b).unwrap().is_some());

    // Non-owner source-scoped token cannot delete another source's recording.
    let (st, _, _) = send_req(
        &app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/recordings/{id_b}"))
            .header(header::AUTHORIZATION, format!("Bearer {src_a_reader_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    assert!(wav_b_path.exists());

    // 7. Missing X-Memophin-Admin: 1 rejected with 403.
    let (st, _, _) = send_req(
        &app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/recordings/{id_a}"))
            .header(header::AUTHORIZATION, format!("Bearer {src_a_reader_tok}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // 8. Own source delete with delete:own succeeds and removes WAV + segment + writes audit log.
    let (st, _, body) = send_req(
        &app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/recordings/{id_a}"))
            .header(header::AUTHORIZATION, format!("Bearer {src_a_reader_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let out_a: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(out_a["ok"], true);
    assert_eq!(out_a["deleted_segments"], 1);
    assert_eq!(out_a["audio_file_deleted"], true);
    assert_eq!(out_a["audio_file_missing"], false);
    assert!(!wav_a_path.exists());
    assert!(state.store.get_recording(id_a).unwrap().is_none());
    let (segs, _) = state.store.list_segments(50, 0, Some("src-a")).unwrap();
    assert!(segs.is_empty(), "linked transcript segments must be deleted");

    // 9. Already-missing audio file + admin+delete:any succeeds cleanly without orphan rows.
    std::fs::remove_file(&wav_b_path).unwrap();
    let (st, _, body) = send_req(
        &app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/recordings/{id_b}"))
            .header(header::AUTHORIZATION, format!("Bearer {admin_del_any_tok}"))
            .header("x-memophin-admin", "1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let out_b: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(out_b["ok"], true);
    assert_eq!(out_b["deleted_segments"], 1);
    assert_eq!(out_b["audio_file_deleted"], false);
    assert_eq!(out_b["audio_file_missing"], true);
    assert!(state.store.get_recording(id_b).unwrap().is_none());
    let (segs_b, _) = state.store.list_segments(50, 0, Some("src-b")).unwrap();
    assert!(segs_b.is_empty());

    // Audit log recorded deletions.
    let audit = memobaton_core::ops::list_audit_log(&state.store, 20, 0).unwrap();
    assert!(audit.iter().any(|e| e.action == "recording.delete"));
}

fn insert_linked_segment(
    store: &memobaton_core::store::Store,
    source_name: &str,
    audio_id: i64,
    text: &str,
) -> i64 {
    let now = to_iso(Utc::now());
    store
        .with_conn(|conn| {
            let source_id: i64 = conn.query_row(
                "SELECT id FROM sources WHERE name = ?1",
                [source_name],
                |r| r.get(0),
            )?;
            let sql = format!(
                "INSERT INTO segments(source_id, audio_id, started_at, ended_at, language, text)
                 VALUES ({source_id}, {audio_id}, '{now}', '{now}', 'zh', '{}')",
                text.replace('\'', "''")
            );
            conn.execute(&sql, [])?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap()
}
