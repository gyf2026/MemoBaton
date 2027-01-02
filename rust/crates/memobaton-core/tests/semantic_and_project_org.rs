//! Integration tests for P1 semantic/hybrid vector search and backend LLM
//! project conversation organizer.

use chrono::Utc;
use memobaton_core::llm::{save_llm_config, LlmConfig, MockLlmProvider};
use memobaton_core::project_organizer::{
    ensure_project_summary_schema, list_pending_projects, read_visible_summary,
    update_manual_notes, ProjectOrganizer, VisibleSummaryResult,
};
use memobaton_core::semantic::{
    disable_embedding_config, hybrid_merge_rrf, load_embedding_config, save_embedding_config,
    ApiKeyUpdate, EmbeddingConfig, EmbeddingProvider, OpenAiCompatEmbeddingProvider,
    SemanticEngine, KV_SEMANTIC_CONFIG,
};
use memobaton_core::store::{generate_uuid_v4, to_iso, Store, KV_LLM_CONFIG};
use rusqlite::{params, Connection};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "memophin-sem-projorg-{label}-{}",
            generate_uuid_v4()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct SynonymMockEmbedder {
    signature: String,
    loaded: AtomicBool,
    unloads: AtomicUsize,
}

impl SynonymMockEmbedder {
    fn new(signature: &str) -> Self {
        Self {
            signature: signature.to_string(),
            loaded: AtomicBool::new(false),
            unloads: AtomicUsize::new(0),
        }
    }

    fn encode(text: &str) -> Vec<f32> {
        let s = text.to_lowercase();
        let mut v = vec![0.0f32; 4];
        if s.contains("咖啡") || s.contains("拿铁") || s.contains("espresso") {
            v[0] = 1.0;
        }
        if s.contains("数据库") || s.contains("sqlite") || s.contains("存储") {
            v[1] = 1.0;
        }
        if s.contains("部署") || s.contains("上线") || s.contains("发布") {
            v[2] = 1.0;
        }
        if v.iter().all(|&x| x == 0.0) {
            v[3] = 1.0;
        }
        v
    }
}

impl EmbeddingProvider for SynonymMockEmbedder {
    fn name(&self) -> &str {
        "synonym-mock"
    }

    fn model_signature(&self) -> String {
        self.signature.clone()
    }

    fn is_available(&self) -> bool {
        true
    }

    fn is_loaded(&self) -> bool {
        self.loaded.load(Ordering::SeqCst)
    }

    fn unload(&self) {
        self.loaded.store(false, Ordering::SeqCst);
        self.unloads.fetch_add(1, Ordering::SeqCst);
    }

    fn asset_bytes(&self) -> u64 {
        4096
    }

    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        self.loaded.store(true, Ordering::SeqCst);
        Ok(texts.iter().map(|t| Self::encode(t)).collect())
    }
}

fn open_raw_conn(store: &Store) -> Connection {
    Connection::open(&store.db_path).unwrap()
}

fn insert_material(
    store: &Store,
    id: &str,
    project_id: &str,
    source: &str,
    session_id: &str,
    user: &str,
    reply: &str,
) {
    let conn = open_raw_conn(store);
    let now = to_iso(Utc::now());
    let turn = serde_json::json!({
        "source": source,
        "user": user,
        "reply": reply,
    })
    .to_string();
    conn.execute(
        "INSERT INTO agent_materials(
            id, scope, source, description, session_id, message_id, turn, occurred_at, received_at
         ) VALUES (?, ?, ?, NULL, ?, NULL, ?, ?, ?)",
        params![
            id,
            format!("p:{project_id}"),
            source,
            session_id,
            turn,
            now,
            now
        ],
    )
    .unwrap();
}

fn ensure_deletion_tables(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS memory_deletions (
            memory_id INTEGER PRIMARY KEY,
            deleted_at TEXT NOT NULL,
            deleted_by TEXT NOT NULL,
            reason TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS material_deletions (
            material_id TEXT PRIMARY KEY,
            deleted_at TEXT NOT NULL,
            deleted_by TEXT NOT NULL,
            reason TEXT NOT NULL DEFAULT ''
        );",
    )
    .unwrap();
}

#[test]
fn synonym_recall_rrf_merging_and_revoked_source_filtering() {
    let tmp = TempDir::new("synonym-rrf");
    let store = Store::open(&tmp.0, false).unwrap();

    let m_owner = store
        .insert_memory(
            "owner",
            "agent",
            "summary",
            "早上喝了一杯冰拿铁",
            None,
            Utc::now(),
        )
        .unwrap();
    let m_secret = store
        .insert_memory(
            "agent:secret",
            "agent",
            "summary",
            "机密数据库迁移方案",
            None,
            Utc::now(),
        )
        .unwrap();
    let m_deleted = store
        .insert_memory(
            "owner",
            "agent",
            "summary",
            "已删除的咖啡记录",
            None,
            Utc::now(),
        )
        .unwrap();
    insert_material(
        &store,
        "mat-a",
        "proj1",
        "agent:a",
        "s1",
        "今天部署上线",
        "完成发布",
    );
    insert_material(
        &store,
        "mat-b",
        "proj1",
        "agent:b",
        "s1",
        "部署内部密钥",
        "已配置",
    );

    let conn = open_raw_conn(&store);
    ensure_deletion_tables(&conn);
    conn.execute(
        "INSERT INTO memory_deletions(memory_id, deleted_at, deleted_by, reason) VALUES (?, ?, 'owner', 'test')",
        params![m_deleted, to_iso(Utc::now())],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO material_deletions(material_id, deleted_at, deleted_by, reason) VALUES ('mat-b', ?, 'owner', 'test')",
        params![to_iso(Utc::now())],
    )
    .unwrap();
    drop(conn);

    let embedder = Arc::new(SynonymMockEmbedder::new("syn-v1"));
    let engine = SemanticEngine::with_provider(embedder.clone(), true, 0.5);

    // Indexes 2 live memories + 1 live material (deleted rows skipped).
    let report = engine.index_pending(&store, 32).unwrap();
    assert_eq!(report.indexed, 3);

    // Synonym query "咖啡" finds "冰拿铁" (and excludes deleted memory).
    let coffee_hits = engine
        .search_vectors(&store, "咖啡", None, None, Some("memory"), 10)
        .unwrap()
        .unwrap();
    assert_eq!(coffee_hits.len(), 1);
    assert_eq!(coffee_hits[0].ref_id, m_owner.to_string());

    // Restricted caller allowed only ["owner"] cannot see "agent:secret".
    let secret_hits = engine
        .search_vectors(
            &store,
            "sqlite",
            None,
            Some(&["owner".to_string()]),
            Some("memory"),
            10,
        )
        .unwrap()
        .unwrap();
    assert!(secret_hits.is_empty());

    // Owner sees "agent:secret" when unrestricted.
    let owner_hits = engine
        .search_vectors(&store, "sqlite", None, None, Some("memory"), 10)
        .unwrap()
        .unwrap();
    assert_eq!(owner_hits.len(), 1);
    assert_eq!(owner_hits[0].ref_id, m_secret.to_string());

    // Material scope + allowed_sources filtering excludes both unauthorized and deleted rows.
    let mat_hits = engine
        .search_vectors(
            &store,
            "发布",
            Some("p:proj1"),
            Some(&["agent:a".to_string()]),
            Some("material"),
            10,
        )
        .unwrap()
        .unwrap();
    assert_eq!(mat_hits.len(), 1);
    assert_eq!(mat_hits[0].ref_id, "mat-a");

    let mat_revoked = engine
        .search_vectors(
            &store,
            "发布",
            Some("p:proj1"),
            Some(&["agent:revoked".to_string()]),
            Some("material"),
            10,
        )
        .unwrap()
        .unwrap();
    assert!(mat_revoked.is_empty());

    // Hybrid RRF fusion boosts items appearing high in both FTS and vector hits.
    let fts_ids = vec!["doc-2".to_string(), "doc-1".to_string()];
    let vec_hits = vec![("doc-1".to_string(), 0.98), ("doc-3".to_string(), 0.72)];
    let fused = hybrid_merge_rrf(&fts_ids, &vec_hits, 60.0);
    assert_eq!(fused.len(), 3);
    assert_eq!(fused[0].0, "doc-1");
}

#[test]
fn disable_low_power_unload_and_model_signature_rotation() {
    let tmp = TempDir::new("lifecycle");
    let store = Store::open(&tmp.0, false).unwrap();
    store
        .insert_memory(
            "owner",
            "agent",
            "summary",
            "数据库备份策略",
            None,
            Utc::now(),
        )
        .unwrap();
    store
        .insert_segment(
            "mic",
            "mic",
            Utc::now(),
            Utc::now(),
            Some("zh"),
            "明天下午讨论部署发布流程",
        )
        .unwrap();

    let v1 = Arc::new(SynonymMockEmbedder::new("model-sig-v1"));
    let engine = SemanticEngine::with_provider(v1.clone(), true, 0.3);

    let r1 = engine.index_pending(&store, 10).unwrap();
    assert_eq!(r1.indexed, 2);
    assert!(v1.is_loaded());

    // Re-running with unchanged content performs zero re-embeds.
    let r1_again = engine.index_pending(&store, 10).unwrap();
    assert_eq!(r1_again.indexed, 0);

    // Enabling low-power immediately unloads and falls back to FTS (Ok(None)).
    engine.set_low_power(true);
    assert!(!v1.is_loaded());
    assert!(v1.unloads.load(Ordering::SeqCst) >= 1);
    assert!(engine.status(&store).low_power_paused);
    assert!(engine
        .search_vectors(&store, "存储", None, None, None, 5)
        .unwrap()
        .is_none());
    assert!(engine.index_pending(&store, 10).unwrap().skipped);

    // Resume and switch model signature -> old vectors cleaned and reindexed.
    engine.set_low_power(false);
    let v2 = Arc::new(SynonymMockEmbedder::new("model-sig-v2"));
    let v2_dyn: Arc<dyn EmbeddingProvider> = v2.clone();
    engine.set_provider(Some(v2_dyn));
    let r2 = engine.index_pending(&store, 10).unwrap();
    assert_eq!(r2.cleaned_old_model, 2);
    assert_eq!(r2.indexed, 2);
    assert_eq!(engine.status(&store).indexed_count, 2);

    // Disabling immediately unloads and returns Ok(None).
    engine.set_enabled(false);
    assert!(!v2.is_loaded());
    assert!(v2.unloads.load(Ordering::SeqCst) >= 1);
    assert!(engine
        .search_vectors(&store, "部署", None, None, None, 5)
        .unwrap()
        .is_none());
}

#[test]
fn mock_local_http_embeddings_and_remote_consent_and_secret_isolation() {
    let tmp = TempDir::new("http-secret");
    let store = Store::open(&tmp.0, false).unwrap();

    // Save a generative LLM config to prove disabling embeddings does NOT disturb it.
    let llm_cfg = LlmConfig {
        provider: "ollama".into(),
        base_url: "http://127.0.0.1:11434".into(),
        model: "qwen2.5".into(),
        api_key: String::new(),
        consent: false,
    };
    save_llm_config(&store, Some(&llm_cfg)).unwrap();

    // Remote non-loopback endpoint without cloud_consent is strictly rejected.
    let remote_denied = EmbeddingConfig {
        enabled: true,
        provider: "openai_compat".into(),
        base_url: "https://api.openai.com/v1".into(),
        model: "text-embedding-3-small".into(),
        min_score: 0.25,
        cloud_consent: false,
        api_key: "sk-denied".into(),
    };
    assert!(remote_denied.validate().is_err());
    assert!(OpenAiCompatEmbeddingProvider::from_config(&remote_denied).is_err());
    assert!(save_embedding_config(
        &store,
        &remote_denied,
        ApiKeyUpdate::Set("sk-denied".into())
    )
    .is_err());

    // Saving remote config WITH consent stores config in app_kv WITHOUT plaintext API key.
    let remote_ok = EmbeddingConfig {
        cloud_consent: true,
        ..remote_denied
    };
    save_embedding_config(
        &store,
        &remote_ok,
        ApiKeyUpdate::Set("sk-embed-super-secret".into()),
    )
    .unwrap();
    let raw_kv = store.get_kv(KV_SEMANTIC_CONFIG).unwrap().unwrap();
    assert!(!raw_kv.contains("sk-embed-super-secret"));
    assert!(!raw_kv.contains("\"api_key\""));
    let loaded = load_embedding_config(&store).unwrap();
    assert_eq!(loaded.api_key, "sk-embed-super-secret");

    // Disable embeddings clears secret and leaves generative LLM untouched.
    disable_embedding_config(&store).unwrap();
    let after_disable = load_embedding_config(&store).unwrap();
    assert!(!after_disable.enabled);
    assert!(after_disable.api_key.is_empty());
    let llm_kv = store.get_kv(KV_LLM_CONFIG).unwrap().unwrap();
    assert!(llm_kv.contains("qwen2.5"));

    // Local loopback HTTP mock `/embeddings` server works without cloud_consent.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap();
        let req = String::from_utf8_lossy(&buf[..n]);
        assert!(req.starts_with("POST /embeddings "));
        assert!(req
            .to_ascii_lowercase()
            .contains("authorization: bearer local-test-key"));
        let body = serde_json::json!({
            "data": [
                { "index": 1, "embedding": [0.0, 3.0, 4.0] },
                { "index": 0, "embedding": [1.0, 0.0, 0.0] }
            ]
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });

    let local_cfg = EmbeddingConfig {
        enabled: true,
        provider: "openai_compat".into(),
        base_url: format!("http://{addr}"),
        model: "local-embed".into(),
        min_score: 0.25,
        cloud_consent: false,
        api_key: "local-test-key".into(),
    };
    let provider = OpenAiCompatEmbeddingProvider::from_config(&local_cfg).unwrap();
    let vecs = provider.embed(&["first".into(), "second".into()]).unwrap();
    server.join().unwrap();

    // Respects `index` sorting and L2 normalization.
    assert_eq!(vecs.len(), 2);
    assert!((vecs[0][0] - 1.0).abs() < 1e-6);
    assert!((vecs[1][1] - 0.6).abs() < 1e-6);
    assert!((vecs[1][2] - 0.8).abs() < 1e-6);
    assert!(provider.is_loaded());
    provider.unload();
    assert!(!provider.is_loaded());
}

#[tokio::test]
async fn project_organizer_incremental_failure_preserve_notes_and_fallbacks() {
    let tmp = TempDir::new("proj-org");
    let store = Store::open(&tmp.0, false).unwrap();
    {
        let conn = open_raw_conn(&store);
        ensure_project_summary_schema(&conn).unwrap();
        ensure_deletion_tables(&conn);
    }

    insert_material(
        &store,
        "m1",
        "memophin",
        "agent:a",
        "s1",
        "需求：本地优先",
        "收到，只用本机",
    );
    update_manual_notes(&store, "memophin", "负责人备注：不要覆盖").unwrap();
    assert_eq!(
        list_pending_projects(&store).unwrap(),
        vec!["memophin".to_string()]
    );

    let organizer = ProjectOrganizer::new();

    // Initial organize with markdown code fences.
    let llm_v1 = MockLlmProvider::fixed(
        "mock-v1",
        "```json\n{\"summary\":\"已确认本地优先架构\",\"overview\":\"Memophin 核心\",\"progress\":[\"完成需求确认\"],\"decisions\":[\"本地优先\"],\"handoff_context\":\"下一步实现存储\"}\n```",
    );
    let o1 = organizer
        .organize_project(&store, &llm_v1, "memophin", false)
        .await
        .unwrap();
    assert_eq!(o1.status, "organized");
    assert_eq!(o1.processed_materials, 1);
    assert!(list_pending_projects(&store).unwrap().is_empty());

    // Skip cleanly without calling LLM when no new materials exist.
    let must_not_call = MockLlmProvider::failing("nope", "LLM should not be invoked");
    let o_skip = organizer
        .organize_project(&store, &must_not_call, "memophin", false)
        .await
        .unwrap();
    assert_eq!(o_skip.status, "skipped_no_new_materials");

    // Add second turn from a SECOND agent identity (`agent:b`).
    insert_material(
        &store,
        "m2",
        "memophin",
        "agent:b",
        "s2",
        "实现向量索引",
        "已完成代码",
    );
    assert_eq!(
        list_pending_projects(&store).unwrap(),
        vec!["memophin".to_string()]
    );

    // LLM failure preserves previous valid summary, metadata, and manual_notes.
    let llm_fail = MockLlmProvider::failing("mock-err", "timeout");
    let o_fail = organizer
        .organize_project(&store, &llm_fail, "memophin", false)
        .await
        .unwrap();
    assert_eq!(o_fail.status, "failed");

    let conn = open_raw_conn(&store);
    match read_visible_summary(&conn, "p:memophin", None) {
        VisibleSummaryResult::Available(rec) => {
            assert_eq!(rec.summary, "已确认本地优先架构");
            assert_eq!(rec.status, "failed");
            assert_eq!(rec.unorganized_turns, 1);
            assert_eq!(rec.manual_notes, "负责人备注：不要覆盖");
        }
        other => panic!("expected Available, got {other:?}"),
    }
    drop(conn);

    // Incremental merge succeeds and includes both agent:a and agent:b in source_set.
    let llm_v2 = MockLlmProvider::fixed(
        "mock-v2",
        "{\"summary\":\"已完成本地优先与向量索引\",\"overview\":\"Memophin 核心\",\"progress\":[\"需求确认\",\"向量索引\"],\"decisions\":[\"本地优先\"],\"handoff_context\":\"开始集成测试\"}",
    );
    let o2 = organizer
        .organize_project(&store, &llm_v2, "memophin", false)
        .await
        .unwrap();
    assert_eq!(o2.status, "organized");
    assert_eq!(o2.processed_materials, 1);

    let conn = open_raw_conn(&store);
    // Restricted caller allowed only agent:a sees RestrictedFallback (zero leak!).
    assert!(matches!(
        read_visible_summary(&conn, "p:memophin", Some(&["agent:a".to_string()])),
        VisibleSummaryResult::RestrictedFallback { reason } if reason == "unauthorized_source"
    ));
    // Caller allowed both agent:a and agent:b sees full summary with preserved manual_notes.
    match read_visible_summary(
        &conn,
        "p:memophin",
        Some(&["agent:a".into(), "agent:b".into()]),
    ) {
        VisibleSummaryResult::Available(rec) => {
            assert_eq!(rec.summary, "已完成本地优先与向量索引");
            assert_eq!(rec.manual_notes, "负责人备注：不要覆盖");
            assert_eq!(rec.source_set, vec!["agent:a", "agent:b"]);
            assert_eq!(rec.unorganized_turns, 0);
        }
        other => panic!("expected Available, got {other:?}"),
    }

    // Deleting covered material m2 invalidates the summary -> RestrictedFallback even for owner.
    conn.execute(
        "INSERT INTO material_deletions(material_id, deleted_at, deleted_by, reason) VALUES ('m2', ?, 'owner', 'privacy')",
        params![to_iso(Utc::now())],
    )
    .unwrap();
    assert!(matches!(
        read_visible_summary(&conn, "p:memophin", None),
        VisibleSummaryResult::RestrictedFallback { reason } if reason == "deleted_material"
    ));
    drop(conn);

    // Force rebuild excludes deleted m2, heals summary, and STILL preserves manual_notes.
    let llm_rebuilt = MockLlmProvider::fixed(
        "mock-v3",
        "{\"summary\":\"重建后仅包含有效记录\",\"overview\":\"Memophin 核心\",\"progress\":[\"需求确认\"],\"decisions\":[\"本地优先\"],\"handoff_context\":\"重新规划向量索引\"}",
    );
    let o_rebuild = organizer
        .organize_project(&store, &llm_rebuilt, "memophin", true)
        .await
        .unwrap();
    assert_eq!(o_rebuild.status, "organized");
    assert_eq!(o_rebuild.processed_materials, 1);

    let conn = open_raw_conn(&store);
    match read_visible_summary(&conn, "p:memophin", Some(&["agent:a".to_string()])) {
        VisibleSummaryResult::Available(rec) => {
            assert_eq!(rec.summary, "重建后仅包含有效记录");
            assert_eq!(rec.source_set, vec!["agent:a"]);
            assert_eq!(rec.covered_material_ids, vec!["m1"]);
            assert_eq!(rec.manual_notes, "负责人备注：不要覆盖");
        }
        other => panic!("expected Available after rebuild, got {other:?}"),
    }
}

struct RecordingEchoLlm {
    prompts: std::sync::Mutex<Vec<String>>,
    echo_prompt: bool,
}

impl RecordingEchoLlm {
    fn new(echo_prompt: bool) -> Self {
        Self {
            prompts: std::sync::Mutex::new(Vec::new()),
            echo_prompt,
        }
    }
    fn recorded(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

impl memobaton_core::llm::LlmProvider for RecordingEchoLlm {
    fn model_name(&self) -> String {
        "mock-rec".to_string()
    }
    fn chat<'a>(
        &'a self,
        messages: &'a [memobaton_core::llm::ChatMessage],
        _max_tokens: Option<u32>,
        _temperature: Option<f32>,
    ) -> memobaton_core::llm::BoxFuture<
        'a,
        Result<memobaton_core::llm::LlmReply, memobaton_core::llm::LlmError>,
    > {
        Box::pin(async move {
            let user_msg = messages
                .iter()
                .rev()
                .find(|m| m.role == "user")
                .map(|m| m.content.clone())
                .unwrap_or_default();
            self.prompts.lock().unwrap().push(user_msg.clone());
            let summary = if self.echo_prompt {
                format!("echo:{user_msg}")
            } else {
                let count = self.prompts.lock().unwrap().len();
                if user_msg.contains("关键纠正：改为仅本地部署") {
                    "已记录关键纠正：改为仅本地部署，禁止上传云端".to_string()
                } else {
                    format!("batch-{count}")
                }
            };
            let text = serde_json::json!({
                "summary": summary,
                "overview": "",
                "progress": [],
                "decisions": [],
                "handoff_context": "",
            })
            .to_string();
            Ok(memobaton_core::llm::LlmReply {
                text,
                model: "mock-rec".to_string(),
            })
        })
    }
}

#[tokio::test]
async fn project_summary_never_ingests_or_leaks_todos_without_commitments_scope() {
    let dir = TempDir::new("p0_02_todo_leak");
    let store = Store::open(&dir.0, false).unwrap();

    store
        .insert_token(
            "writer",
            "tok_w",
            &[
                "memory:read",
                "memory:write",
                "commitments:read",
                "commitments:write",
                "project:todo-leak",
            ],
            "w",
        )
        .unwrap();
    store
        .insert_token(
            "mem-only",
            "tok_mo",
            &["memory:read", "project:todo-leak"],
            "mo",
        )
        .unwrap();
    let writer = store.verify_token("tok_w").unwrap().unwrap();
    let mem_only = store.verify_token("tok_mo").unwrap().unwrap();

    store
        .handoff(
            &writer,
            "report",
            &serde_json::json!({
                "project_id": "todo-leak",
                "session_id": "s1",
                "message_id": "m1",
                "turn": { "source": "original", "user": "讨论公开架构", "reply": "收到" }
            }),
        )
        .unwrap();
    store
        .handoff(
            &writer,
            "create_todo",
            &serde_json::json!({
                "project_id": "todo-leak",
                "session_id": "s1",
                "message_id": "t1",
                "title": "TODO_SECRET_SALARY_99"
            }),
        )
        .unwrap();

    let rec_llm = RecordingEchoLlm::new(true);
    let org = ProjectOrganizer::new();
    let out = org
        .organize_project(&store, &rec_llm, "todo-leak", false)
        .await
        .unwrap();
    assert_eq!(out.status, "organized");

    // (a) Prompt sent to LLM MUST NOT contain structured todo data.
    let prompts = rec_llm.recorded();
    assert_eq!(prompts.len(), 1);
    assert!(
        !prompts[0].contains("TODO_SECRET_SALARY_99"),
        "LLM prompt leaked structured todo: {}",
        prompts[0]
    );

    // (b) Token without commitments:read MUST NOT see todo in summary or progress.
    let mo_handoff = store
        .handoff(
            &mem_only,
            "get_handoff",
            &serde_json::json!({ "project_id": "todo-leak" }),
        )
        .unwrap();
    assert!(!mo_handoff.to_string().contains("TODO_SECRET_SALARY_99"));

    // (c) Token with commitments:read sees todo in progress.open_todos.
    let w_handoff = store
        .handoff(
            &writer,
            "get_handoff",
            &serde_json::json!({ "project_id": "todo-leak" }),
        )
        .unwrap();
    assert!(w_handoff["progress"]["open_todos"]
        .to_string()
        .contains("TODO_SECRET_SALARY_99"));
}

#[tokio::test]
async fn project_organizer_watermark_advances_only_for_sent_materials_over_24k_utf8() {
    let dir = TempDir::new("p1_01_utf8_batch");
    let store = Store::open(&dir.0, false).unwrap();

    // Each "中" is 3 UTF-8 bytes; 5000 chars = 15,000 bytes.
    let chunk = "中".repeat(5_000);
    assert_eq!(chunk.len(), 15_000);
    insert_material(&store, "m1", "cn-batch", "agent:1", "s1", &chunk, "ok1");
    insert_material(&store, "m2", "cn-batch", "agent:1", "s1", &chunk, "ok2");
    insert_material(
        &store,
        "m3",
        "cn-batch",
        "agent:1",
        "s1",
        "关键纠正：改为仅本地部署，禁止上传云端",
        "好的",
    );

    let conn = open_raw_conn(&store);
    let r1: i64 = conn
        .query_row("SELECT rowid FROM agent_materials WHERE id='m1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let r2: i64 = conn
        .query_row("SELECT rowid FROM agent_materials WHERE id='m2'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let r3: i64 = conn
        .query_row("SELECT rowid FROM agent_materials WHERE id='m3'", [], |r| {
            r.get(0)
        })
        .unwrap();
    drop(conn);

    let rec_llm = RecordingEchoLlm::new(false);
    let org = ProjectOrganizer::new(); // default 24,000 byte limit

    // Run 1: only m1 fits (15,000 bytes; adding m2 would exceed 24,000 bytes).
    let o1 = org
        .organize_project(&store, &rec_llm, "cn-batch", false)
        .await
        .unwrap();
    assert_eq!(o1.status, "organized");
    assert_eq!(o1.processed_materials, 1);
    assert_eq!(o1.covered_seq, r1);
    assert!(!rec_llm.recorded()[0].contains("关键纠正：改为仅本地部署"));
    let conn = open_raw_conn(&store);
    match read_visible_summary(&conn, "p:cn-batch", None) {
        VisibleSummaryResult::Available(rec) => assert_eq!(rec.unorganized_turns, 2),
        other => panic!("expected Available, got {other:?}"),
    }
    drop(conn);

    // Run 2: m2 (~15 KB) + m3 (critical Chinese correction) both fit within 24,000 bytes.
    let o2 = org
        .organize_project(&store, &rec_llm, "cn-batch", false)
        .await
        .unwrap();
    assert_eq!(o2.status, "organized");
    assert_eq!(o2.processed_materials, 2);
    assert_eq!(o2.covered_seq, r3);
    assert!(rec_llm.recorded()[1].contains("关键纠正：改为仅本地部署"));
    let conn = open_raw_conn(&store);
    match read_visible_summary(&conn, "p:cn-batch", None) {
        VisibleSummaryResult::Available(rec) => {
            assert_eq!(rec.unorganized_turns, 0);
            assert!(rec.summary.contains("改为仅本地部署"));
        }
        other => panic!("expected Available, got {other:?}"),
    }
    let _ = r2;
}

#[tokio::test]
async fn deleting_organized_material_invalidates_summary_and_reorganizes_cleanly_without_leak() {
    let dir = TempDir::new("p0_del_summary");
    let store = Store::open(&dir.0, false).unwrap();

    store
        .insert_token("owner", "tok_own", &["owner"], "console")
        .unwrap();
    let owner = store.verify_token("tok_own").unwrap().unwrap();

    let m1 = store
        .handoff(
            &owner,
            "report",
            &serde_json::json!({
                "project_id": "del-sum",
                "session_id": "s1",
                "message_id": "m1",
                "turn": { "source": "original", "user": "公开需求：本地优先", "reply": "明白" }
            }),
        )
        .unwrap();
    let m2 = store
        .handoff(
            &owner,
            "report",
            &serde_json::json!({
                "project_id": "del-sum",
                "session_id": "s1",
                "message_id": "m2",
                "turn": { "source": "original", "user": "秘密内容：DELETE_ME_SECRET_42", "reply": "收到" }
            }),
        )
        .unwrap();
    update_manual_notes(&store, "del-sum", "人工保留备注").unwrap();

    let llm = RecordingEchoLlm::new(true);
    let org = ProjectOrganizer::new();
    let o1 = org
        .organize_project(&store, &llm, "del-sum", false)
        .await
        .unwrap();
    assert_eq!(o1.status, "organized");
    assert!(llm.recorded()[0].contains("DELETE_ME_SECRET_42"));

    // Path A: delete_material immediately invalidates auto summary while preserving manual_notes.
    store
        .handoff(
            &owner,
            "delete_material",
            &serde_json::json!({
                "project_id": "del-sum",
                "material_id": m2["material_id"],
                "reason": "user deleted"
            }),
        )
        .unwrap();
    let h_after_del = store
        .handoff(&owner, "get_handoff", &serde_json::json!({ "project_id": "del-sum" }))
        .unwrap();
    assert!(!h_after_del.to_string().contains("DELETE_ME_SECRET_42"));
    assert_eq!(h_after_del["summary_status"], "not_organized");
    assert!(h_after_del["organized_summary"].is_null());
    assert_eq!(h_after_del["unorganized_turns"], 1);
    assert!(list_pending_projects(&store)
        .unwrap()
        .contains(&"del-sum".to_string()));

    // Next incremental organize (force_rebuild=false) MUST NOT send deleted secret or old summary.
    let o2 = org
        .organize_project(&store, &llm, "del-sum", false)
        .await
        .unwrap();
    assert_eq!(o2.status, "organized");
    assert_eq!(o2.processed_materials, 1);
    assert!(
        !llm.recorded()[1].contains("DELETE_ME_SECRET_42"),
        "LLM prompt leaked deleted material/summary: {}",
        llm.recorded()[1]
    );
    let h_reorg = store
        .handoff(&owner, "get_handoff", &serde_json::json!({ "project_id": "del-sum" }))
        .unwrap();
    assert_eq!(h_reorg["summary_status"], "ready");
    assert_eq!(h_reorg["unorganized_turns"], 0);
    assert!(!h_reorg.to_string().contains("DELETE_ME_SECRET_42"));
    assert_eq!(h_reorg["organized_summary"]["manual_notes"], "人工保留备注");

    // Path B (defense in depth): direct insert into material_deletions bypassing delete_material.
    let m3 = store
        .handoff(
            &owner,
            "report",
            &serde_json::json!({
                "project_id": "del-sum",
                "session_id": "s1",
                "message_id": "m3",
                "turn": { "source": "original", "user": "BYPASS_DELETE_SECRET_99", "reply": "ok" }
            }),
        )
        .unwrap();
    org.organize_project(&store, &llm, "del-sum", false)
        .await
        .unwrap();
    {
        let conn = open_raw_conn(&store);
        conn.execute(
            "INSERT INTO material_deletions(material_id, deleted_at, deleted_by, reason) VALUES (?1, ?2, 'ext', 'ext')",
            params![m3["material_id"].as_str().unwrap(), to_iso(Utc::now())],
        )
        .unwrap();
    }
    assert!(list_pending_projects(&store)
        .unwrap()
        .contains(&"del-sum".to_string()));
    let o3 = org
        .organize_project(&store, &llm, "del-sum", false)
        .await
        .unwrap();
    assert_eq!(o3.status, "organized");
    assert!(
        !llm.recorded().last().unwrap().contains("BYPASS_DELETE_SECRET_99"),
        "LLM prompt leaked bypassed deleted material/summary"
    );
    let h_b = store
        .handoff(&owner, "get_handoff", &serde_json::json!({ "project_id": "del-sum" }))
        .unwrap();
    assert_eq!(h_b["summary_status"], "ready");
    assert_eq!(h_b["unorganized_turns"], 0);
    assert!(!h_b.to_string().contains("BYPASS_DELETE_SECRET_99"));
    assert_eq!(h_b["organized_summary"]["manual_notes"], "人工保留备注");

    // Path C: deleting ALL remaining materials cleanly returns not_organized with 0 unorganized_turns.
    store
        .handoff(
            &owner,
            "delete_material",
            &serde_json::json!({ "project_id": "del-sum", "material_id": m1["material_id"] }),
        )
        .unwrap();
    let o4 = org
        .organize_project(&store, &llm, "del-sum", false)
        .await
        .unwrap();
    assert_eq!(o4.status, "skipped_no_new_materials");
    let h_empty = store
        .handoff(&owner, "get_handoff", &serde_json::json!({ "project_id": "del-sum" }))
        .unwrap();
    assert_eq!(h_empty["summary_status"], "not_organized");
    assert_eq!(h_empty["unorganized_turns"], 0);
    let conn = open_raw_conn(&store);
    let notes: String = conn
        .query_row(
            "SELECT manual_notes FROM project_summaries WHERE scope='p:del-sum'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(notes, "人工保留备注");
}

#[test]
fn hybrid_turn_search_filters_visibility_and_keeps_user_words_separate_from_replies() {
    use memobaton_core::handoff::RecentTurnsQuery;
    use serde_json::json;
    let dir = TempDir::new("raw-turns");
    let store = Store::open(&dir.0, false).unwrap();
    let key = memobaton_core::store::mint_token();
    store.create_token_with_sources("reader", &key, &["memory:read", "project:demo"],
        "test", "test", "reader", Some(vec!["agent:1".into()])).unwrap();
    let reader = store.verify_token(&key).unwrap().unwrap();
    insert_material(&store,"m1","demo","agent:1","one","冰拿铁","已上线");
    insert_material(&store,"m2","demo","agent:1","two","数据库","要杯拿铁");
    insert_material(&store,"m3","demo","agent:2","one","咖啡","不应看到");
    insert_material(&store,"m4","other","agent:1","one","咖啡","不应看到");
    let engine = SemanticEngine::with_provider(Arc::new(SynonymMockEmbedder::new("test")), true, 0.5);
    assert_eq!(engine.index_pending(&store, 16).unwrap().indexed, 4);
    let recall = |args: serde_json::Value| {
        store.handoff_with_semantic(&reader, "recall", &args, Some(&engine)).unwrap()
    };
    let user = json!({"project_id":"demo","mode":"user_inputs","query":"咖啡"});
    let inputs = recall(user.clone());
    assert_eq!(inputs["search_mode"], "hybrid");
    assert_eq!(inputs["user_inputs"].as_array().unwrap().len(), 1);
    assert_eq!(inputs["user_inputs"][0]["material_id"], "m1");
    let mut q = user.clone();
    q["hybrid"] = json!(false);
    assert_eq!(recall(q)["user_inputs"], json!([]));
    let mut q = user.clone();
    q["mode"] = json!("dialogue");
    assert_eq!(recall(q.clone())["user_inputs"].as_array().unwrap().len(), 2);
    q["order"] = json!("desc");
    q["session_id"] = json!("two");
    let page = recall(q.clone());
    assert_eq!(page["user_inputs"].as_array().unwrap().len(), 1);
    assert_eq!(page["user_inputs"][0]["material_id"], "m2");
    q["source"] = json!("agent:2");
    assert_eq!(recall(q)["user_inputs"], json!([]));
    let req = RecentTurnsQuery { include_reply:true, query:"咖啡".into(),session_id: Some("one".into()),..Default::default() };
    let turns = store.search_project_turns(&reader, "demo", &req, Some(&engine)).unwrap();
    assert_eq!(turns["items"], inputs["user_inputs"]);
    // The explicit project:demo scope also applies to hybrid search.
    assert!(matches!(
        store.search_project_turns(&reader, "other", &req, Some(&engine)),
        Err(memobaton_core::handoff::HandoffError::Forbidden)
    ));
    engine.set_low_power(true);
    assert_eq!(recall(user.clone())["user_inputs"],json!([]));
    engine.set_low_power(false);
    open_raw_conn(&store).execute(
        "INSERT INTO material_deletions(material_id, deleted_at, deleted_by, reason) VALUES ('m1', ?, 'owner', 'test')",
        params![to_iso(Utc::now())],
    ).unwrap();
    assert_eq!(recall(user)["user_inputs"], json!([]));
}
