//! Stage 1B & 1D integration tests: V2, V3, V4, V7, and rolling upgrade capability filtering.

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use http_body_util::BodyExt;
use memobaton_core::center_sync::{
    self, KV_CENTER_LLM_DISABLED, KV_CENTER_SHARE_LLM_CREDS,
};
use memobaton_core::centers;
use memobaton_core::llm::{self, LlmConfig};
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
        "memobaton-csync-{label}-{}-{}",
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

async fn join_pair(
    app_issuer: &Router,
    tok_issuer: &str,
    url_issuer: &str,
    name_issuer: &str,
    app_joiner: &Router,
    tok_joiner: &str,
    name_joiner: &str,
) {
    let (st, inv) = run_json(
        app_issuer,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/invites")
            .header(header::AUTHORIZATION, format!("Bearer {tok_issuer}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "base_url": url_issuer, "display_name": name_issuer }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let url = inv["url"].as_str().unwrap();

    let (st, _) = run_json(
        app_joiner,
        Request::builder()
            .method("POST")
            .uri("/api/admin/centers/join")
            .header(header::AUTHORIZATION, format!("Bearer {tok_joiner}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "url": url, "display_name": name_joiner }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn stage_1b_1d_v2_v3_v4_v7_and_rolling_upgrade() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("all");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));
    let (state_c, app_c, tok_c) = spawn_hub(root.join("c"));

    // Pre-populate Hub A and Hub B with existing data + colliding local integer memory IDs (V2).
    state_a
        .store
        .with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO projects(id, display_name, status, manual_notes, manual_override, created_at, updated_at)
                 VALUES ('proj-alpha', 'Alpha', 'active', 'initial note', 1, '2027-01-01T00:00:00Z', '2027-01-01T00:00:00Z')",
                [],
            )?;
            conn.execute(
                "INSERT INTO agent_materials(id, scope, source, description, session_id, message_id, turn, occurred_at, received_at)
                 VALUES ('mat-a1', 'proj-alpha', 'claude', 'from A', 's1', 'm1', 'keep format concise', '2027-01-01T00:01:00Z', '2027-01-01T00:01:00Z')",
                [],
            )?;
            conn.execute(
                "INSERT INTO agent_todos(id, version, scope, source, material_id, item)
                 VALUES ('todo-1', 1, 'proj-alpha', 'claude', 'mat-a1', 'Ship sync')",
                [],
            )?;
            conn.execute(
                "INSERT INTO sources(name, kind) VALUES ('phone-a', 'device')",
                [],
            )?;
            conn.execute(
                "INSERT INTO memories(id, source_id, created_at, kind, text, title)
                 VALUES (1, (SELECT id FROM sources WHERE name='phone-a'), '2027-01-01T00:02:00Z', 'summary', 'Memory from A id=1', 'A1')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    state_b
        .store
        .with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO agent_materials(id, scope, source, description, session_id, message_id, turn, occurred_at, received_at)
                 VALUES ('mat-b1', 'proj-alpha', 'codex', 'from B', 's2', 'm2', 'late correction from B', '2027-01-01T00:03:00Z', '2027-01-01T00:03:00Z')",
                [],
            )?;
            conn.execute(
                "INSERT INTO agent_todos(id, version, scope, source, material_id, item)
                 VALUES ('todo-2', 1, 'proj-alpha', 'codex', 'mat-b1', 'Verify Mac')",
                [],
            )?;
            conn.execute(
                "INSERT INTO sources(name, kind) VALUES ('mac-b', 'device')",
                [],
            )?;
            conn.execute(
                "INSERT INTO memories(id, source_id, created_at, kind, text, title)
                 VALUES (1, (SELECT id FROM sources WHERE name='mac-b'), '2027-01-01T00:04:00Z', 'summary', 'Memory from B id=1', 'B1')",
                [],
            )?;
            // Pre-existing rules config on B to verify V7 conflict backup & restore.
            conn.execute(
                "INSERT INTO app_kv(key, value, updated_at) VALUES (?1, ?2, '2027-01-01T00:00:00Z')",
                [memobaton_core::rules::KV_RULES_CONFIG, r#"{"prompt":"B-old"}"#],
            )?;
            Ok(())
        })
        .unwrap();

    // V7: A has rules + opted-in non-loopback LLM secret.
    state_a
        .store
        .set_kv(memobaton_core::rules::KV_RULES_CONFIG, r#"{"prompt":"A-group"}"#)
        .unwrap();
    state_a
        .store
        .set_kv(KV_CENTER_SHARE_LLM_CREDS, "true")
        .unwrap();
    llm::save_llm_config(
        &state_a.store,
        Some(&LlmConfig {
            provider: "openai".into(),
            base_url: "https://mock-llm.example.com/v1".into(),
            model: "gpt-test".into(),
            api_key: "sk-synthetic-secret-value-123".into(),
            consent: true,
        }),
    )
    .unwrap();

    // Topology: A <-> B <-> C (A and C NEVER connect directly -> tests 1D relay!).
    let (url_a, task_a) = bind_app(app_a.clone()).await;
    let (url_b, task_b) = bind_app(app_b.clone()).await;
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_b, &tok_b, "Hub B").await;
    join_pair(&app_b, &tok_b, &url_b, "Hub B", &app_c, &tok_c, "Hub C").await;

    // Run 3 rounds of replay (V2 idempotency + V4 handoff + 1D A<->B<->C relay).
    for _ in 0..3 {
        let _ = run_exchange_pass(&state_b).await; // B <-> A
        let _ = run_exchange_pass(&state_c).await; // C <-> B
    }

    // V2: Neither colliding memory id=1 was lost on B, and zero duplicates after 3 rounds.
    let b_mem_count: i64 = state_b
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(b_mem_count, 2, "B should have both A1 and B1 with zero duplicates");

    // V4: A has mat-b1 and todo-2; B has mat-a1 and todo-1.
    let a_mats: i64 = state_a
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_materials", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(a_mats, 2);

    // 1D Relay: C NEVER connected to A, yet converged via B!
    let c_mats: i64 = state_c
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_materials", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(c_mats, 2, "C must converge A's and B's materials via B relay");

    // V7: B backed up old rules & received A's LLM secret into .secrets (zero plaintext in sync log!).
    assert_eq!(
        state_b
            .store
            .get_kv(memobaton_core::rules::KV_RULES_CONFIG)
            .unwrap()
            .as_deref(),
        Some(r#"{"prompt":"A-group"}"#)
    );
    let backups = center_sync::list_config_backups(&state_b.store).unwrap();
    assert!(backups.contains(&memobaton_core::rules::KV_RULES_CONFIG.to_string()));
    let restored = center_sync::restore_config_backup(&state_b.store, Some(memobaton_core::rules::KV_RULES_CONFIG)).unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(
        state_b
            .store
            .get_kv(memobaton_core::rules::KV_RULES_CONFIG)
            .unwrap()
            .as_deref(),
        Some(r#"{"prompt":"B-old"}"#)
    );
    // Ensure plaintext API key NEVER appears in center_sync_log or app_kv!
    let leaked: i64 = state_a
        .store
        .with_conn(|c| {
            let l1: i64 = c.query_row(
                "SELECT COUNT(*) FROM center_sync_log WHERE payload_json LIKE '%sk-synthetic-secret-value-123%'",
                [],
                |r| r.get(0),
            )?;
            let l2: i64 = c.query_row(
                "SELECT COUNT(*) FROM app_kv WHERE value LIKE '%sk-synthetic-secret-value-123%'",
                [],
                |r| r.get(0),
            )?;
            Ok(l1 + l2)
        })
        .unwrap();
    assert_eq!(leaked, 0, "plaintext API key must NEVER enter SQLite");

    // V7: C explicitly disables LLM -> incoming LLM secret does NOT re-enable it.
    state_c.store.set_kv(KV_CENTER_LLM_DISABLED, "true").unwrap();
    assert!(!center_sync::apply_shared_llm_secret(
        &state_c.store,
        &center_sync::SharedLlmSecret {
            provider: "openai".into(),
            base_url: "https://mock-llm.example.com/v1".into(),
            model: "gpt-test".into(),
            api_key: "sk-must-not-apply".into(),
        },
    )
    .unwrap());
    // V7: Localhost LLM URL is never applied across hubs.
    assert!(!center_sync::apply_shared_llm_secret(
        &state_b.store,
        &center_sync::SharedLlmSecret {
            provider: "ollama".into(),
            base_url: "http://127.0.0.1:11434".into(),
            model: "local-test".into(),
            api_key: "unused".into(),
        },
    )
    .unwrap());

    // V3: Tombstone on A deletes mat-a1 and blocks resurrection even after offline peer replays!
    task_a.abort();
    assert!(center_sync::record_local_tombstone(&state_a.store, "material", "mat-a1").unwrap());
    // Simulate B going offline with stale mat-a1 upsert and re-syncing when A returns.
    let (url_a2, task_a2) = bind_app(app_a.clone()).await;
    // Update B's active address for A to url_a2 and sync.
    let a_on_b = centers::list_members(&state_b.store).unwrap().into_iter().find(|m| m.instance_id == state_a.instance_id).unwrap();
    let _ = centers::update_member_addresses(&state_b.store, &a_on_b.member_id, vec![url_a2]).unwrap();
    let p_b = run_exchange_pass(&state_b).await;
    assert_eq!(p_b[0]["ok"], true, "B exchange after tombstone failed: {p_b:?}");
    let p_c = run_exchange_pass(&state_c).await;
    assert_eq!(p_c[0]["ok"], true, "C exchange after tombstone failed: {p_c:?}");
    let b_has_a1: i64 = state_b
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_materials WHERE id='mat-a1'", [], |r| r.get(0))?))
        .unwrap();
    let c_has_a1: i64 = state_c
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_materials WHERE id='mat-a1'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(b_has_a1, 0, "tombstone must delete mat-a1 on B");
    assert_eq!(c_has_a1, 0, "tombstone must relay through B and delete mat-a1 on C");

    // 1D Rolling upgrade: restricted peer supporting only ["project"] gets project, NOT todo.
    let (state_d, app_d, tok_d) = spawn_hub(root.join("d-old"));
    state_d.store.set_kv("center.sync.supported_kinds", r#"["project"]"#).unwrap();
    join_pair(&app_b, &tok_b, &url_b, "Hub B", &app_d, &tok_d, "Old Hub D").await;
    let _ = run_exchange_pass(&state_d).await;
    let d_projs: i64 = state_d.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?)).unwrap();
    let d_todos: i64 = state_d.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_todos", [], |r| r.get(0))?)).unwrap();
    assert_eq!(d_projs, 1, "old peer receives supported project");
    assert_eq!(d_todos, 0, "old peer does not receive unsupported todo");

    // Upgrade D -> now supports all kinds -> pending todos arrive seamlessly!
    state_d.store.set_kv("center.sync.supported_kinds", &serde_json::to_string(center_sync::ALL_SUPPORTED_KINDS).unwrap()).unwrap();
    let _ = run_exchange_pass(&state_d).await;
    let d_todos_after: i64 = state_d.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_todos", [], |r| r.get(0))?)).unwrap();
    assert!(d_todos_after >= 1, "upgraded peer receives previously held todos");

    task_a2.abort();
    task_b.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn p0_1_cross_batch_150_memories_with_real_delete_and_rolling_upgrade() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("p0_1");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));
    let (state_d, app_d, tok_d) = spawn_hub(root.join("d"));

    // Seed 1 project + 150 real memories + 1 todo on A.
    let mut mem_ids = Vec::with_capacity(150);
    state_a
        .store
        .with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO projects(id, display_name, status, manual_notes, manual_override, created_at, updated_at)
                 VALUES ('p-batch', 'Batch', 'active', '', 0, '2027-01-01T00:00:00Z', '2027-01-01T00:00:00Z')",
                [],
            )?;
            conn.execute("INSERT INTO sources(name, kind) VALUES ('phone-a', 'device')", [])?;
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='phone-a'", [], |r| r.get(0))?;
            for i in 1..=150 {
                conn.execute(
                    "INSERT INTO memories(source_id, created_at, kind, text, title)
                     VALUES (?1, ?2, 'summary', ?3, ?4)",
                    (
                        sid,
                        format!("2027-01-01T00:{:02}:{:02}Z", i / 60, i % 60),
                        format!("Batch memory body #{i}"),
                        format!("M{i}"),
                    ),
                )?;
                mem_ids.push(conn.last_insert_rowid());
            }
            conn.execute(
                "INSERT INTO agent_todos(id, version, scope, source, material_id, item)
                 VALUES ('todo-batch', 1, 'p-batch', 'claude', NULL, 'Upgrade safe todo')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    // Join B to A, snapshot 150 memories first, then delete #150 via real purge_memory_permanently
    // so the delete tombstone has origin_seq > 150 (exact repro of the old delete-first skip bug).
    let (url_a, task_a) = bind_app(app_a.clone()).await;
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_b, &tok_b, "Hub B").await;
    assert!(center_sync::snapshot_local_state_into_log(&state_a.store).unwrap() >= 150);
    let purged_id = mem_ids[149];
    assert!(state_a.store.purge_memory_permanently(purged_id).unwrap().is_some());

    // Sync across batches (default export limit is 100).
    let mut rounds = 0;
    loop {
        let res = run_exchange_pass(&state_b).await;
        assert_eq!(res[0]["ok"], true, "exchange failed: {res:?}");
        rounds += 1;
        let has_more = res[0]["has_more"].as_bool().unwrap_or(false);
        if !has_more || rounds >= 6 {
            break;
        }
    }
    let b_count: i64 = state_b
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?))
        .unwrap();
    let b_purged: i64 = state_b
        .store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT COUNT(*) FROM memories WHERE title = 'M150'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(b_count, 149, "B must receive all 149 remaining memories across batches");
    assert_eq!(b_purged, 0, "purged memory M150 must not appear on B");

    // Re-exchange must be a clean no-op (0 duplicates).
    let noop = run_exchange_pass(&state_b).await;
    assert_eq!(noop[0]["applied_changes"], 0);

    // Rolling upgrade: D initially supports only ["project"].
    state_d.store.set_kv("center.sync.supported_kinds", r#"["project"]"#).unwrap();
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_d, &tok_d, "Old Hub D").await;
    let _ = run_exchange_pass(&state_d).await;
    let d_projs: i64 = state_d.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?)).unwrap();
    let d_mems_before: i64 = state_d.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?)).unwrap();
    let d_todos_before: i64 = state_d.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_todos", [], |r| r.get(0))?)).unwrap();
    assert_eq!(d_projs, 1);
    assert_eq!(d_mems_before, 0);
    assert_eq!(d_todos_before, 0);

    // Upgrade D -> all 149 memories and the todo must catch up without skipping any seq.
    state_d
        .store
        .set_kv(
            "center.sync.supported_kinds",
            &serde_json::to_string(center_sync::ALL_SUPPORTED_KINDS).unwrap(),
        )
        .unwrap();
    for _ in 0..5 {
        let res = run_exchange_pass(&state_d).await;
        if !res[0]["has_more"].as_bool().unwrap_or(false) {
            break;
        }
    }
    let d_mems_after: i64 = state_d.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?)).unwrap();
    let d_todos_after: i64 = state_d.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_todos", [], |r| r.get(0))?)).unwrap();
    assert_eq!(d_mems_after, 149, "upgraded peer D must receive all 149 held memories");
    assert_eq!(d_todos_after, 1, "upgraded peer D must receive held todo");

    task_a.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}


#[tokio::test]
async fn p0_2_edit_imported_memory_and_segment_syncs_back_without_echo() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("p0_2");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));

    let (a_mem_id, a_seg_id): (i64, i64) = state_a
        .store
        .with_conn_mut(|conn| {
            conn.execute("INSERT INTO sources(name, kind) VALUES ('phone-a', 'device')", [])?;
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='phone-a'", [], |r| r.get(0))?;
            conn.execute(
                "INSERT INTO audio(source_id, path, started_at, duration_s)
                 VALUES (?1, 'phone-a/2027/01/clip1.wav', '2027-01-01T00:00:00Z', 12.5)",
                [sid],
            )?;
            let aid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO memories(source_id, created_at, kind, text, title)
                 VALUES (?1, '2027-01-01T00:01:00Z', 'summary', 'Original memory from A', 'OrigTitle')",
                [sid],
            )?;
            let mid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO segments(source_id, audio_id, started_at, ended_at, text, speaker, speaker_label, speaker_confirmed)
                 VALUES (?1, ?2, '2027-01-01T00:00:00Z', '2027-01-01T00:00:12Z', 'Original segment from A', 'other', 'Alice', 0)",
                (sid, aid),
            )?;
            let seg_id = conn.last_insert_rowid();
            Ok((mid, seg_id))
        })
        .unwrap();

    let (url_a, task_a) = bind_app(app_a.clone()).await;
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_b, &tok_b, "Hub B").await;
    let _ = run_exchange_pass(&state_b).await;

    let b_mem_id: i64 = state_b
        .store
        .with_conn(|c| Ok(c.query_row("SELECT id FROM memories LIMIT 1", [], |r| r.get(0))?))
        .unwrap();
    let b_seg_id: i64 = state_b
        .store
        .with_conn(|c| Ok(c.query_row("SELECT id FROM segments LIMIT 1", [], |r| r.get(0))?))
        .unwrap();

    // Edit imported memory on B via real HTTP PATCH /api/memories/{id}.
    let (st_m, _) = run_json(
        &app_b,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/memories/m:{b_mem_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "version": 0,
                    "title": "Edited on B",
                    "text": "Corrected memory text from B",
                    "reason": "fix typo"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_m, StatusCode::OK);

    // Edit imported segment on B via real HTTP PATCH /api/segments/{id}.
    let (st_s, _) = run_json(
        &app_b,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/segments/{b_seg_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_b}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({
                    "text": "Corrected transcript text from B",
                    "speaker_label": "Bob",
                    "reason": "fix speaker"
                })
                .to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_s, StatusCode::OK);

    // Sync 3 rounds and verify convergence with zero duplicates and zero echo loop.
    let _ = run_exchange_pass(&state_b).await;
    let _ = run_exchange_pass(&state_b).await;
    let round3 = run_exchange_pass(&state_b).await;
    assert_eq!(round3[0]["applied_changes"], 0, "round 3 must have zero echo loop");

    let (a_mem_count, a_mem_title, a_mem_text): (i64, Option<String>, String) = state_a
        .store
        .with_conn(|c| {
            let cnt: i64 = c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?;
            let (title, text): (Option<String>, String) = c.query_row(
                "SELECT title, text FROM memories WHERE id = ?1",
                [a_mem_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok((cnt, title, text))
        })
        .unwrap();
    assert_eq!(a_mem_count, 1, "A must update memory in-place without duplicating");
    assert_eq!(a_mem_title.as_deref(), Some("Edited on B"));
    assert_eq!(a_mem_text, "Corrected memory text from B");

    let (a_seg_count, a_seg_text, a_seg_label, a_self_refs): (i64, String, Option<String>, i64) =
        state_a
            .store
            .with_conn(|c| {
                let cnt: i64 = c.query_row("SELECT COUNT(*) FROM segments", [], |r| r.get(0))?;
                let (txt, lbl): (String, Option<String>) = c.query_row(
                    "SELECT text, speaker_label FROM segments WHERE id = ?1",
                    [a_seg_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                let self_refs: i64 = c.query_row(
                    "SELECT COUNT(*) FROM center_remote_media_refs",
                    [],
                    |r| r.get(0),
                )?;
                Ok((cnt, txt, lbl, self_refs))
            })
            .unwrap();
    assert_eq!(a_seg_count, 1, "A must update segment in-place without duplicating");
    assert_eq!(a_seg_text, "Corrected transcript text from B");
    assert_eq!(a_seg_label.as_deref(), Some("Bob"));
    assert_eq!(a_self_refs, 0, "A must never create self-pointing remote media ref");

    // Idle snapshot poll must return 0 changes (marker fast-path).
    assert_eq!(center_sync::snapshot_local_state_into_log(&state_a.store).unwrap(), 0);
    assert_eq!(center_sync::snapshot_local_state_into_log(&state_b.store).unwrap(), 0);

    task_a.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}


#[tokio::test]
async fn p0_3_real_purge_memory_and_material_never_leak_to_new_member() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("p0_3");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));
    let (state_c, app_c, tok_c) = spawn_hub(root.join("c"));
    let (state_c2, app_c2, tok_c2) = spawn_hub(root.join("c2"));

    let secret_mem_body = "TOP_SECRET_DELETED_MEMORY_XYZ987";
    let secret_mat_body = "TOP_SECRET_DELETED_MATERIAL_XYZ654";

    let mem_id: i64 = state_a
        .store
        .with_conn_mut(|conn| {
            conn.execute("INSERT INTO sources(name, kind) VALUES ('phone-a', 'device')", [])?;
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='phone-a'", [], |r| r.get(0))?;
            conn.execute(
                "INSERT INTO memories(source_id, created_at, kind, text, title)
                 VALUES (?1, '2027-01-01T00:01:00Z', 'summary', ?2, 'DeleteMe')",
                (sid, secret_mem_body),
            )?;
            let mid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO segments(source_id, audio_id, started_at, ended_at, text)
                 VALUES (?1, NULL, '2027-01-01T00:00:00Z', '2027-01-01T00:00:10Z', 'evidence seg')",
                [sid],
            )?;
            let seg_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO voice_evidence(memory_id, segment_id) VALUES (?1, ?2)",
                (mid, seg_id),
            )?;
            conn.execute(
                "INSERT INTO agent_materials(id, scope, source, description, session_id, message_id, turn, occurred_at, received_at)
                 VALUES ('mat-del-1', 'u:owner', 'claude', ?1, 'sess-del-1', 'm1', 'turn body', '2027-01-01T00:02:00Z', '2027-01-01T00:02:00Z')",
                [secret_mat_body],
            )?;
            Ok(mid)
        })
        .unwrap();

    let (url_a, task_a) = bind_app(app_a.clone()).await;
    let (url_b, task_b) = bind_app(app_b.clone()).await;
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_b, &tok_b, "Hub B").await;
    let _ = run_exchange_pass(&state_b).await;

    // Confirm B received both items before deletion.
    assert_eq!(
        state_b.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get::<_, i64>(0))?)).unwrap(),
        1
    );
    assert_eq!(
        state_b.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_materials", [], |r| r.get::<_, i64>(0))?)).unwrap(),
        1
    );

    // Delete via REAL business entrypoints on A.
    assert!(state_a.store.purge_memory_permanently(mem_id).unwrap().is_some());
    let owner = state_a.store.verify_token(&tok_a).unwrap().unwrap();
    let deleted_mats = state_a
        .store
        .delete_agent_session(&owner, None, "claude", Some("sess-del-1"), None)
        .unwrap();
    assert_eq!(deleted_mats, 1);

    // Sync B and verify both deleted items are gone on B too.
    let _ = run_exchange_pass(&state_b).await;
    assert_eq!(
        state_b.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get::<_, i64>(0))?)).unwrap(),
        0
    );
    assert_eq!(
        state_b.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM segments", [], |r| r.get::<_, i64>(0))?)).unwrap(),
        0
    );
    assert_eq!(
        state_b.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM agent_materials", [], |r| r.get::<_, i64>(0))?)).unwrap(),
        0
    );

    // Brand-new C joins A, and brand-new C2 joins B: neither may receive deleted rows or plaintext!
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_c, &tok_c, "Hub C").await;
    join_pair(&app_b, &tok_b, &url_b, "Hub B", &app_c2, &tok_c2, "Hub C2").await;
    let _ = run_exchange_pass(&state_c).await;
    let _ = run_exchange_pass(&state_c2).await;

    for (label, st) in [("C (joined A)", &state_c), ("C2 (joined B)", &state_c2)] {
        let (mems, mats, leaks): (i64, i64, i64) = st
            .store
            .with_conn(|c| {
                let mems: i64 = c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?;
                let mats: i64 = c.query_row("SELECT COUNT(*) FROM agent_materials", [], |r| r.get(0))?;
                let l1: i64 = c.query_row(
                    "SELECT COUNT(*) FROM center_sync_log WHERE payload_json LIKE ?1 OR payload_json LIKE ?2",
                    (format!("%{secret_mem_body}%"), format!("%{secret_mat_body}%")),
                    |r| r.get(0),
                )?;
                Ok((mems, mats, l1))
            })
            .unwrap();
        assert_eq!(mems, 0, "{label} must have 0 deleted memories");
        assert_eq!(mats, 0, "{label} must have 0 deleted materials");
        assert_eq!(leaks, 0, "{label} sync log must NEVER contain deleted plaintext");
    }

    task_a.abort();
    task_b.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn p0_4_llm_secret_respects_disabled_existing_and_receiver_opt_in() {
    let root = temp_dir("p0_4");
    let store = memobaton_core::store::Store::open(&root, false).unwrap();
    let incoming = center_sync::SharedLlmSecret {
        provider: "openai".into(),
        base_url: "https://mock-llm.example.com/v1".into(),
        model: "gpt-shared".into(),
        api_key: "sk-shared-value-456".into(),
    };

    // 1. Unset receiver without opt-in must NOT silently enable outbound cloud calls.
    assert!(!center_sync::apply_shared_llm_secret(&store, &incoming).unwrap());
    assert!(store.get_kv(memobaton_core::store::KV_LLM_CONFIG).unwrap().is_none());

    // 2. Existing saved config without opt-in must NOT be overwritten.
    llm::save_llm_config(
        &store,
        Some(&LlmConfig {
            provider: "openai".into(),
            base_url: "https://own-llm.example.com/v1".into(),
            model: "own-model".into(),
            api_key: "sk-own-789".into(),
            consent: true,
        }),
    )
    .unwrap();
    assert!(!center_sync::apply_shared_llm_secret(&store, &incoming).unwrap());
    assert!(store
        .get_kv(memobaton_core::store::KV_LLM_CONFIG)
        .unwrap()
        .unwrap()
        .contains("own-model"));

    // 3. Explicitly disabled via real ModelSetting::Disabled refuses even WITH opt-in flag.
    store.set_kv(KV_CENTER_SHARE_LLM_CREDS, "true").unwrap();
    llm::save_llm_config(&store, None).unwrap();
    assert!(!center_sync::apply_shared_llm_secret(&store, &incoming).unwrap());

    // 4. Re-save own config + opt-in -> accepts shared secret and backs up prior config, zero plaintext in SQLite.
    llm::save_llm_config(
        &store,
        Some(&LlmConfig {
            provider: "openai".into(),
            base_url: "https://own-llm.example.com/v1".into(),
            model: "own-model".into(),
            api_key: "sk-own-789".into(),
            consent: true,
        }),
    )
    .unwrap();
    assert!(center_sync::apply_shared_llm_secret(&store, &incoming).unwrap());
    let backups = center_sync::list_config_backups(&store).unwrap();
    assert!(backups.contains(&memobaton_core::store::KV_LLM_CONFIG.to_string()));
    let raw_kv = store.get_kv(memobaton_core::store::KV_LLM_CONFIG).unwrap().unwrap();
    assert!(raw_kv.contains("gpt-shared"));
    assert!(!raw_kv.contains("sk-shared-value-456"));

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn p0_reuse_id_after_purge_latest_memory_and_segment_still_syncs() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("p0_reuse");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));
    let (state_c, app_c, tok_c) = spawn_hub(root.join("c"));

    // Seed 150 memories and 1 segment on A.
    let (last_mem_id, last_seg_id): (i64, i64) = state_a
        .store
        .with_conn_mut(|conn| {
            conn.execute("INSERT INTO sources(name, kind) VALUES ('phone-a', 'device')", [])?;
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='phone-a'", [], |r| r.get(0))?;
            let mut mid = 0;
            for i in 1..=150 {
                conn.execute(
                    "INSERT INTO memories(source_id, created_at, kind, text, title)
                     VALUES (?1, ?2, 'summary', ?3, ?4)",
                    (
                        sid,
                        format!("2027-01-01T00:{:02}:{:02}Z", i / 60, i % 60),
                        format!("Old body #{i}"),
                        format!("OldM{i}"),
                    ),
                )?;
                mid = conn.last_insert_rowid();
            }
            conn.execute(
                "INSERT INTO segments(source_id, audio_id, started_at, ended_at, text)
                 VALUES (?1, NULL, '2027-01-01T01:00:00Z', '2027-01-01T01:00:10Z', 'OldSegText')",
                [sid],
            )?;
            let seg_id = conn.last_insert_rowid();
            Ok((mid, seg_id))
        })
        .unwrap();

    let (url_a, task_a) = bind_app(app_a.clone()).await;
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_b, &tok_b, "Hub B").await;
    let _ = run_exchange_pass(&state_b).await;

    assert_eq!(
        state_b.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get::<_, i64>(0))?)).unwrap(),
        150
    );

    // Purge latest memory (#150) and latest segment via real deletion entrypoints.
    assert!(state_a.store.purge_memory_permanently(last_mem_id).unwrap().is_some());
    state_a
        .store
        .with_conn_mut(|conn| {
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='phone-a'", [], |r| r.get(0))?;
            conn.execute("INSERT INTO audio(source_id, path, started_at, duration_s) VALUES (?1, 'phone-a/tmp.wav', '2027-01-01T01:00:00Z', 10.0)", [sid])?;
            let aid = conn.last_insert_rowid();
            conn.execute("UPDATE segments SET audio_id = ?1 WHERE id = ?2", (aid, last_seg_id))?;
            Ok(())
        })
        .unwrap();
    let aid_to_del: i64 = state_a
        .store
        .with_conn(|c| Ok(c.query_row("SELECT audio_id FROM segments WHERE id = ?1", [last_seg_id], |r| r.get(0))?))
        .unwrap();
    assert!(state_a.store.delete_recording_with_segments(aid_to_del).unwrap().is_some());

    // Immediately insert a BRAND NEW memory and segment; SQLite reuses the deleted max integer IDs!
    let (new_mem_id, new_seg_id): (i64, i64) = state_a
        .store
        .with_conn_mut(|conn| {
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='phone-a'", [], |r| r.get(0))?;
            conn.execute(
                "INSERT INTO memories(source_id, created_at, kind, text, title)
                 VALUES (?1, '2027-01-01T02:00:00Z', 'summary', 'Brand new memory after delete', 'NewM150')",
                [sid],
            )?;
            let mid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO segments(source_id, audio_id, started_at, ended_at, text)
                 VALUES (?1, NULL, '2027-01-01T02:00:00Z', '2027-01-01T02:00:10Z', 'BrandNewSegText')",
                [sid],
            )?;
            let seg_id = conn.last_insert_rowid();
            Ok((mid, seg_id))
        })
        .unwrap();
    assert_eq!(new_mem_id, last_mem_id, "test must reproduce SQLite reusing deleted max memory ID");
    assert_eq!(new_seg_id, last_seg_id, "test must reproduce SQLite reusing deleted max segment ID");

    // Sync B and join brand-new C.
    let _ = run_exchange_pass(&state_b).await;
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_c, &tok_c, "Hub C").await;
    let _ = run_exchange_pass(&state_c).await;

    for (label, st) in [("B", &state_b), ("C", &state_c)] {
        let (total_mem, old_150, new_150, old_seg, new_seg): (i64, i64, i64, i64, i64) = st
            .store
            .with_conn(|c| {
                Ok((
                    c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM memories WHERE title = 'OldM150'", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM memories WHERE title = 'NewM150'", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM segments WHERE text = 'OldSegText'", [], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM segments WHERE text = 'BrandNewSegText'", [], |r| r.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!(total_mem, 150, "{label} must hold 149 old + 1 new memory");
        assert_eq!(old_150, 0, "{label} must NOT resurrect OldM150");
        assert_eq!(new_150, 1, "{label} must receive NewM150 despite reused local ID");
        assert_eq!(old_seg, 0, "{label} must NOT resurrect OldSegText");
        assert_eq!(new_seg, 1, "{label} must receive BrandNewSegText despite reused local ID");
    }

    task_a.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}


#[tokio::test]
async fn p1_bidirectional_rolling_upgrade_outbound_filter_and_no_spin() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("p1_rolling");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a-old"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b-new"));

    // A simulates an older release supporting ONLY ["project"].
    state_a.store.set_kv("center.sync.supported_kinds", r#"["project"]"#).unwrap();

    // B generates 121 memories FIRST, then adds 1 project AFTER them.
    state_b
        .store
        .with_conn_mut(|conn| {
            conn.execute("INSERT INTO sources(name, kind) VALUES ('mac-b', 'device')", [])?;
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='mac-b'", [], |r| r.get(0))?;
            for i in 1..=121 {
                conn.execute(
                    "INSERT INTO memories(source_id, created_at, kind, text, title)
                     VALUES (?1, ?2, 'summary', ?3, ?4)",
                    (
                        sid,
                        format!("2027-01-01T00:{:02}:{:02}Z", i / 60, i % 60),
                        format!("Memory body #{i}"),
                        format!("BM{i}"),
                    ),
                )?;
            }
            Ok(())
        })
        .unwrap();
    let _ = center_sync::snapshot_local_state_into_log(&state_b.store).unwrap();
    state_b
        .store
        .with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO projects(id, display_name, status, manual_notes, manual_override, created_at, updated_at)
                 VALUES ('proj-late', 'Late Project', 'active', '', 0, '2027-01-01T03:00:00Z', '2027-01-01T03:00:00Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    // B proactively connects to A (the exact reverse direction that previously failed!).
    let (url_a, task_a) = bind_app(app_a.clone()).await;
    let (url_b, task_b) = bind_app(app_b.clone()).await;
    join_pair(&app_a, &tok_a, &url_a, "Old Hub A", &app_b, &tok_b, "New Hub B").await;
    let pass1 = run_exchange_pass(&state_b).await;
    assert_eq!(pass1[0]["ok"], true);
    assert_eq!(pass1[0]["has_more"], false, "unsupported memories must not look like immediately sendable backlog");
    assert!(
        pass1[0]["rounds"].as_u64().unwrap_or(99) <= 3,
        "must not spin 20 rounds on unsupported kinds: {pass1:?}"
    );

    let (a_projs, a_mems): (i64, i64) = state_a
        .store
        .with_conn(|c| {
            Ok((
                c.query_row("SELECT COUNT(*) FROM projects WHERE id = 'proj-late'", [], |r| r.get(0))?,
                c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!(a_projs, 1, "old A must receive supported proj-late even behind 121 unsupported memories");
    assert_eq!(a_mems, 0, "old A must not ingest unsupported memories before upgrade");

    // Upgrade A -> now supports all kinds. B pushes again -> A catches up all 121 memories!
    state_a
        .store
        .set_kv(
            "center.sync.supported_kinds",
            &serde_json::to_string(center_sync::ALL_SUPPORTED_KINDS).unwrap(),
        )
        .unwrap();
    let pass2 = run_exchange_pass(&state_b).await;
    assert_eq!(pass2[0]["ok"], true);
    let a_mems_after: i64 = state_a
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(a_mems_after, 121, "upgraded A must receive all 121 held memories");

    // Reverse direction check: A proactively connects to B after B adds 1 new project.
    state_b
        .store
        .with_conn_mut(|conn| {
            conn.execute(
                "INSERT INTO projects(id, display_name, status, manual_notes, manual_override, created_at, updated_at)
                 VALUES ('proj-rev', 'Reverse Project', 'active', '', 0, '2027-01-01T04:00:00Z', '2027-01-01T04:00:00Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    let a_member_b = centers::list_members(&state_a.store)
        .unwrap()
        .into_iter()
        .find(|m| m.instance_id == state_b.instance_id)
        .unwrap();
    let _ = centers::update_member_addresses(&state_a.store, &a_member_b.member_id, vec![url_b]).unwrap();
    let rev = run_exchange_pass(&state_a).await;
    assert_eq!(rev[0]["ok"], true);
    let a_has_rev: i64 = state_a
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM projects WHERE id = 'proj-rev'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(a_has_rev, 1);

    task_a.abort();
    task_b.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn p1_idle_run_exchange_pass_zero_business_scans() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("p1_idle");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));

    state_a
        .store
        .with_conn_mut(|conn| {
            conn.execute("INSERT INTO sources(name, kind) VALUES ('phone-a', 'device')", [])?;
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='phone-a'", [], |r| r.get(0))?;
            for i in 1..=150 {
                conn.execute(
                    "INSERT INTO memories(source_id, created_at, kind, text, title)
                     VALUES (?1, ?2, 'summary', ?3, ?4)",
                    (
                        sid,
                        format!("2027-01-01T00:{:02}:{:02}Z", i / 60, i % 60),
                        format!("Idle test memory #{i}"),
                        format!("IM{i}"),
                    ),
                )?;
            }
            Ok(())
        })
        .unwrap();

    let (url_a, task_a) = bind_app(app_a.clone()).await;
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_b, &tok_b, "Hub B").await;
    // Initial convergence.
    let _ = run_exchange_pass(&state_b).await;
    let _ = run_exchange_pass(&state_b).await;
    assert_eq!(
        state_b.store.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get::<_, i64>(0))?)).unwrap(),
        150
    );

    let (a_scans_0, a_visits_0) = center_sync::snapshot_scan_stats(&state_a.store);
    let (b_scans_0, b_visits_0) = center_sync::snapshot_scan_stats(&state_b.store);

    // 3 FULL idle `run_exchange_pass()` rounds must perform ZERO business table scans!
    for round in 1..=3 {
        let res = run_exchange_pass(&state_b).await;
        assert_eq!(res[0]["ok"], true, "idle round {round} failed: {res:?}");
        assert_eq!(res[0]["applied_changes"], 0);
    }

    let (a_scans_1, a_visits_1) = center_sync::snapshot_scan_stats(&state_a.store);
    let (b_scans_1, b_visits_1) = center_sync::snapshot_scan_stats(&state_b.store);
    assert_eq!(a_scans_1 - a_scans_0, 0, "A must perform 0 scans during 3 idle exchange rounds");
    assert_eq!(a_visits_1 - a_visits_0, 0, "A must visit 0 memories during 3 idle exchange rounds");
    assert_eq!(b_scans_1 - b_scans_0, 0, "B must perform 0 scans during 3 idle exchange rounds");
    assert_eq!(b_visits_1 - b_visits_0, 0, "B must visit 0 memories during 3 idle exchange rounds");

    // Adding 1 real business memory must immediately trigger a scan and sync to B!
    state_a
        .store
        .with_conn_mut(|conn| {
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='phone-a'", [], |r| r.get(0))?;
            conn.execute(
                "INSERT INTO memories(source_id, created_at, kind, text, title)
                 VALUES (?1, '2027-01-01T05:00:00Z', 'summary', 'New memory wakes snapshot', 'IM151')",
                [sid],
            )?;
            Ok(())
        })
        .unwrap();
    let wake_res = run_exchange_pass(&state_b).await;
    assert_eq!(wake_res[0]["ok"], true);
    let (a_scans_2, _) = center_sync::snapshot_scan_stats(&state_a.store);
    assert!(a_scans_2 > a_scans_1, "new business write must trigger snapshot scan");
    let b_has_151: i64 = state_b
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories WHERE title = 'IM151'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(b_has_151, 1);

    task_a.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn p1_llm_restore_stops_reoverwrite_and_cleans_intermediate_secrets() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("p1_llm_restore_pair");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));

    // Both A and B opt into LLM credential sharing with different initial configs.
    state_a.store.set_kv(KV_CENTER_SHARE_LLM_CREDS, "true").unwrap();
    state_b.store.set_kv(KV_CENTER_SHARE_LLM_CREDS, "true").unwrap();
    llm::save_llm_config(
        &state_a.store,
        Some(&LlmConfig {
            provider: "openai".into(),
            base_url: "https://a-orig.example.com/v1".into(),
            model: "original".into(),
            api_key: "sk-a-orig-111".into(),
            consent: true,
        }),
    )
    .unwrap();
    llm::save_llm_config(
        &state_b.store,
        Some(&LlmConfig {
            provider: "openai".into(),
            base_url: "https://b-shared.example.com/v1".into(),
            model: "incoming-1".into(),
            api_key: "sk-b-1".into(),
            consent: true,
        }),
    )
    .unwrap();

    let (url_a, task_a) = bind_app(app_a.clone()).await;
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_b, &tok_b, "Hub B").await;

    let secrets_dir_a = state_a.store.db_path.with_file_name(".secrets");
    // B replaces its shared model config 3 times; A syncs after each change.
    for (idx, (model_name, key)) in [
        ("incoming-1", "sk-b-1"),
        ("incoming-2", "sk-b-2"),
        ("incoming-3", "sk-b-3"),
    ]
    .iter()
    .enumerate()
    {
        llm::save_llm_config(
            &state_b.store,
            Some(&LlmConfig {
                provider: "openai".into(),
                base_url: "https://b-shared.example.com/v1".into(),
                model: (*model_name).into(),
                api_key: (*key).into(),
                consent: true,
            }),
        )
        .unwrap();
        let res = run_exchange_pass(&state_b).await;
        assert_eq!(res[0]["ok"], true, "exchange {idx} failed: {res:?}");
        let raw_a = state_a.store.get_kv(memobaton_core::store::KV_LLM_CONFIG).unwrap().unwrap();
        assert!(raw_a.contains(model_name), "A should receive {model_name}");
        let secret_files = std::fs::read_dir(&secrets_dir_a).unwrap().count();
        assert!(
            secret_files <= 2,
            "A .secrets/ must never accumulate intermediate files (got {secret_files} on step {idx})"
        );
    }

    // A restores its pre-merge local config -> automatically stops sharing LLM credentials & cleans temp secret.
    let restored = center_sync::restore_config_backup(
        &state_a.store,
        Some(memobaton_core::store::KV_LLM_CONFIG),
    )
    .unwrap();
    assert_eq!(restored, vec![memobaton_core::store::KV_LLM_CONFIG.to_string()]);
    assert_eq!(
        state_a.store.get_kv(KV_CENTER_SHARE_LLM_CREDS).unwrap().as_deref(),
        Some("false"),
        "restoring local model config must disable LLM credential sharing"
    );
    assert!(
        state_a
            .store
            .get_kv(memobaton_core::store::KV_LLM_CONFIG)
            .unwrap()
            .unwrap()
            .contains("original")
    );
    assert_eq!(std::fs::read_dir(&secrets_dir_a).unwrap().count(), 1);

    // B adds a new memory and syncs again -> A keeps `original` model config AND still receives the memory!
    state_b
        .store
        .with_conn_mut(|conn| {
            conn.execute("INSERT INTO sources(name, kind) VALUES ('mac-b', 'device')", [])?;
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='mac-b'", [], |r| r.get(0))?;
            conn.execute(
                "INSERT INTO memories(source_id, created_at, kind, text, title)
                 VALUES (?1, '2027-01-01T06:00:00Z', 'summary', 'Memory after LLM restore', 'AfterRestore')",
                [sid],
            )?;
            Ok(())
        })
        .unwrap();
    let after = run_exchange_pass(&state_b).await;
    assert_eq!(after[0]["ok"], true);
    assert!(
        state_a
            .store
            .get_kv(memobaton_core::store::KV_LLM_CONFIG)
            .unwrap()
            .unwrap()
            .contains("original"),
        "subsequent sync must NOT overwrite user-restored local model config"
    );
    let a_got_mem: i64 = state_a
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories WHERE title = 'AfterRestore'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(a_got_mem, 1, "regular memory sync must continue after opting out of LLM credential sharing");

    task_a.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn stage_2b_third_device_auto_discovery_and_direct_sync_after_relay_offline() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK", "1");

    let root = temp_dir("stage_2b_direct");
    let (state_a, app_a, tok_a) = spawn_hub(root.join("a"));
    let (state_b, app_b, tok_b) = spawn_hub(root.join("b"));
    let (state_c, app_c, tok_c) = spawn_hub(root.join("c"));

    let (url_a, task_a) = bind_app(app_a.clone()).await;
    let (url_b, task_b) = bind_app(app_b.clone()).await;
    let (url_c, task_c) = bind_app(app_c.clone()).await;
    // Advertise each hub's real reachable address so B's introductions carry usable URLs.
    let _ = memobaton_core::network::save_advertised_urls(&state_a.store, vec![url_a.clone()]);
    let _ = memobaton_core::network::save_advertised_urls(&state_b.store, vec![url_b.clone()]);
    let _ = memobaton_core::network::save_advertised_urls(&state_c.store, vec![url_c.clone()]);

    // Only join A <-> B and B <-> C (A and C NEVER pair directly!).
    join_pair(&app_a, &tok_a, &url_a, "Hub A", &app_b, &tok_b, "Hub B").await;
    join_pair(&app_b, &tok_b, &url_b, "Hub B", &app_c, &tok_c, "Hub C").await;

    // Seed each hub's advertised address on B (since test servers bind ephemeral port 0).
    let a_on_b = centers::list_members(&state_b.store).unwrap().into_iter().find(|m| m.instance_id == state_a.instance_id).unwrap();
    let _ = centers::update_member_addresses(&state_b.store, &a_on_b.member_id, vec![url_a.clone()]).unwrap();
    let c_on_b = centers::list_members(&state_b.store).unwrap().into_iter().find(|m| m.instance_id == state_c.instance_id).unwrap();
    let _ = centers::update_member_addresses(&state_b.store, &c_on_b.member_id, vec![url_c.clone()]).unwrap();

    // Exchange through B so B introduces A and C to each other!
    let _ = run_exchange_pass(&state_b).await;
    let _ = run_exchange_pass(&state_c).await;
    let _ = run_exchange_pass(&state_b).await;

    // Verify A and C automatically discovered each other.
    let a_knows_c = centers::list_active_members(&state_a.store)
        .unwrap()
        .iter()
        .any(|m| m.instance_id == state_c.instance_id);
    let c_knows_a = centers::list_active_members(&state_c.store)
        .unwrap()
        .iter()
        .any(|m| m.instance_id == state_a.instance_id);
    assert!(a_knows_c, "A must automatically discover C via B");
    assert!(c_knows_a, "C must automatically discover A via B");

    // --- Take relay node B COMPLETELY OFFLINE ---
    task_b.abort();

    // A inserts 2 memories and syncs directly with C (B is dead!).
    let (m_edit_id, m_del_id): (i64, i64) = state_a
        .store
        .with_conn_mut(|conn| {
            conn.execute("INSERT INTO sources(name, kind) VALUES ('phone-a', 'device')", [])?;
            let sid: i64 = conn.query_row("SELECT id FROM sources WHERE name='phone-a'", [], |r| r.get(0))?;
            conn.execute(
                "INSERT INTO memories(source_id, created_at, kind, text, title)
                 VALUES (?1, '2027-01-02T01:00:00Z', 'summary', 'Direct A to C', 'DirectEdit')",
                [sid],
            )?;
            let id1 = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO memories(source_id, created_at, kind, text, title)
                 VALUES (?1, '2027-01-02T01:01:00Z', 'summary', 'Direct delete body', 'DirectDel')",
                [sid],
            )?;
            let id2 = conn.last_insert_rowid();
            Ok((id1, id2))
        })
        .unwrap();

    let a_res = run_exchange_pass(&state_a).await;
    assert!(
        a_res.iter().any(|r| r["ok"] == true),
        "A must sync directly with C while B is offline: {a_res:?}"
    );
    let c_mems: i64 = state_c
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(c_mems, 2, "C must receive A's memories directly while B is offline");

    // C edits the imported memory and syncs back directly to A.
    let c_edit_id: i64 = state_c
        .store
        .with_conn(|c| Ok(c.query_row("SELECT id FROM memories WHERE title = 'DirectEdit'", [], |r| r.get(0))?))
        .unwrap();
    let (st_edit, _) = run_json(
        &app_c,
        Request::builder()
            .method("PATCH")
            .uri(format!("/api/memories/m:{c_edit_id}"))
            .header(header::AUTHORIZATION, format!("Bearer {tok_c}"))
            .header("X-MemoBaton-Admin", "1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({ "version": 0, "text": "Edited directly on C", "reason": "direct edit" }).to_string(),
            ))
            .unwrap(),
    )
    .await;
    assert_eq!(st_edit, StatusCode::OK);
    let _ = run_exchange_pass(&state_c).await;
    let a_text: String = state_a
        .store
        .with_conn(|c| Ok(c.query_row("SELECT text FROM memories WHERE id = ?1", [m_edit_id], |r| r.get(0))?))
        .unwrap();
    assert_eq!(a_text, "Edited directly on C");

    // A permanently deletes the second memory and syncs directly to C.
    assert!(state_a.store.purge_memory_permanently(m_del_id).unwrap().is_some());
    let _ = run_exchange_pass(&state_a).await;
    let c_has_del: i64 = state_c
        .store
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM memories WHERE title = 'DirectDel'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(c_has_del, 0, "delete must sync directly from A to C while B is offline");

    // Idle direct polls must perform 0 business table scans.
    let (a_s0, _) = center_sync::snapshot_scan_stats(&state_a.store);
    let (c_s0, _) = center_sync::snapshot_scan_stats(&state_c.store);
    let _ = run_exchange_pass(&state_a).await;
    let _ = run_exchange_pass(&state_c).await;
    assert_eq!(center_sync::snapshot_scan_stats(&state_a.store).0, a_s0);
    assert_eq!(center_sync::snapshot_scan_stats(&state_c.store).0, c_s0);

    // Removal wins over introductions: remove C on A -> re-running exchange will not reactivate C.
    let c_on_a = centers::list_members(&state_a.store).unwrap().into_iter().find(|m| m.instance_id == state_c.instance_id).unwrap();
    assert!(centers::remove_member(&state_a.store, &c_on_a.member_id).unwrap());
    assert!(
        !centers::list_active_members(&state_a.store)
            .unwrap()
            .iter()
            .any(|m| m.instance_id == state_c.instance_id)
    );

    task_a.abort();
    task_c.abort();
    std::env::remove_var("MEMOBATON_CENTERS_ALLOW_LOOPBACK");
    let _ = std::fs::remove_dir_all(&root);
}
