//! Integration tests for recovery and ops core modules.

use memobaton_core::{audio, ops, recovery, store};
use chrono::Utc;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use store::{generate_uuid_v4, Store};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "memophin-rso-{}-{}-{}",
        label,
        std::process::id(),
        generate_uuid_v4()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_owner(store: &Store, name: &str) -> (String, store::Principal) {
    let raw = store::mint_token();
    store
        .insert_token(name, &raw, &["owner"], "desktop-console")
        .unwrap();
    let p = store.verify_token(&raw).unwrap().unwrap();
    (raw, p)
}

fn create_project_agent(
    store: &Store,
    name: &str,
    scopes: &[&str],
    allowed_sources: Option<Vec<String>>,
) -> store::Principal {
    let raw = store::mint_token();
    store
        .create_token_with_sources(
            name,
            &raw,
            scopes,
            "agent-cli",
            "test",
            name,
            allowed_sources,
        )
        .unwrap();
    store.verify_token(&raw).unwrap().unwrap()
}

fn write_fake_secret_dir(data_dir: &Path, name: &str, file: &str, content: &str) {
    let dir = data_dir.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(file), content).unwrap();
}

// ---------------------------------------------------------------------------
// 1. Recovery: backup, list, verify, restore, negative security cases
// ---------------------------------------------------------------------------

#[test]
fn backup_verify_list_restore_preserves_state_and_excludes_secrets() {
    let root = temp_dir("recovery-full");
    let _cleanup = Cleanup(root.clone());
    let src_dir = root.join("src");
    let backup_dir = root.join("backups");
    let dst_dir = root.join("restored");

    let missing_list = recovery::list_backups(&root.join("no-such-backups")).unwrap();
    assert!(missing_list.is_empty());

    let src = Store::open(&src_dir, false).unwrap();
    let instance_id = src.ensure_instance_id().unwrap();
    let (owner_raw, owner) = create_owner(&src, "owner-1");
    let agent_raw = store::mint_token();
    src.create_token_with_sources(
        "agent-a",
        &agent_raw,
        &[
            "project:proj-a",
            "memory:read",
            "memory:write",
            "commitments:read",
            "commitments:write",
            "review:manage",
        ],
        "agent-cli",
        "test",
        "agent-a",
        None,
    )
    .unwrap();
    let agent = src.verify_token(&agent_raw).unwrap().unwrap();

    // Populate memories, segments, runtime heartbeat, and handoff turn/fact/edit/todo.
    let now = Utc::now();
    src.insert_memory(
        "mic",
        "mic",
        "summary",
        "Backup summary memory",
        Some("Title"),
        now,
    )
    .unwrap();
    src.insert_segment(
        "mic",
        "mic",
        now,
        now,
        Some("en"),
        "Original transcript text",
    )
    .unwrap();
    src.set_runtime_status("serve", r#"{"running":true,"pid":4242}"#)
        .unwrap();

    // Non-secret llm.config (api_key empty, secret_id reference only) is allowed.
    src.set_kv(
        store::KV_LLM_CONFIG,
        r#"{"provider":"openai","model":"gpt-4o-mini","api_key":"","secret_id":"00000000-0000-0000-0000-000000000001"}"#,
    )
    .unwrap();
    // Place secret files in .secrets and .sync_secrets that must NEVER be copied.
    write_fake_secret_dir(&src_dir, ".secrets", "model-0001", "SUPER_SECRET_MODEL_KEY");
    write_fake_secret_dir(
        &src_dir,
        ".sync_secrets",
        "peer-1",
        "SUPER_SECRET_SYNC_TOKEN",
    );

    let report_args = json!({
        "project_id": "proj-a",
        "session_id": "sess-1",
        "message_id": "msg-1",
        "turn": { "source": "original", "user": "Remember the launch date", "reply": "Got it, noted." },
        "items": [{ "type": "decision", "topic_key": "launch", "statement": "Launch on Monday" }]
    });
    let mat = src.handoff(&agent, "report", &report_args).unwrap();
    let fact_id = mat["fact_ids"][0].as_str().unwrap().to_string();

    // Correction on fact.
    src.handoff(
        &agent,
        "update_fact",
        &json!({
            "project_id": "proj-a",
            "fact_id": fact_id,
            "version": 0,
            "statement": "Launch on Tuesday",
            "reason": "updated schedule"
        }),
    )
    .unwrap();

    // Todo.
    src.handoff(
        &agent,
        "create_todo",
        &json!({
            "project_id": "proj-a",
            "session_id": "sess-1",
            "message_id": "todo-1",
            "title": "Verify backup restore",
            "material_id": mat["material_id"]
        }),
    )
    .unwrap();

    let m1 = recovery::create_backup(&src, &backup_dir).unwrap();
    assert!(!m1.secrets_included);
    assert_eq!(m1.instance_id, instance_id);
    assert_eq!(m1.schema_version, store::SCHEMA_VERSION);
    assert_eq!(m1.counts.memories, 1);
    assert_eq!(m1.counts.segments, 1);
    assert_eq!(m1.counts.agent_materials, 1);
    assert_eq!(m1.counts.agent_todos, 1);
    assert_eq!(m1.counts.tokens, 2);
    assert!(!backup_dir.join(".secrets").exists());
    assert!(!backup_dir.join(".sync_secrets").exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&m1.path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let sidecar_mode = fs::metadata(Path::new(&m1.path).with_extension("meta.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(sidecar_mode, 0o600);
    }

    // Second backup lists newest first.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let m2 = recovery::create_backup(&src, &backup_dir).unwrap();
    let list = recovery::list_backups(&backup_dir).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].backup_id, m2.backup_id);
    assert_eq!(list[1].backup_id, m1.backup_id);

    let verified = recovery::verify_backup(Path::new(&m1.path)).unwrap();
    assert_eq!(verified.checksum_matched, Some(true));
    assert!(verified.quick_check_ok);
    assert!(verified.foreign_key_ok);

    // Restore into fresh directory.
    let rr = recovery::restore_snapshot(Path::new(&m1.path), &dst_dir).unwrap();
    assert!(!rr.secrets_restored);
    assert!(rr.reauth_required);
    assert_eq!(rr.instance_id, instance_id);
    assert_eq!(rr.counts, m1.counts);
    assert!(!dst_dir.join(".secrets").exists());
    assert!(!dst_dir.join(".sync_secrets").exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let db_mode = fs::metadata(&rr.db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(db_mode, 0o600);
    }

    // Verify runtime_status heartbeat was reset.
    let conn = Connection::open(&rr.db_path).unwrap();
    let serve_status: String = conn
        .query_row(
            "SELECT value_json FROM runtime_status WHERE key = 'serve'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let serve_val: Value = serde_json::from_str(&serve_status).unwrap();
    assert_eq!(serve_val["stopped"], true);
    drop(conn);

    // Open restored Store: ALL pre-restore tokens must be revoked and dead.
    let restored = Store::open(&dst_dir, false).unwrap();
    assert!(restored.verify_token(&owner_raw).unwrap().is_none());
    assert!(restored.verify_token(&agent_raw).unwrap().is_none());
    let r_tokens = restored.list_tokens().unwrap();
    assert!(r_tokens.iter().any(|t| t.name == owner.name && t.revoked_at.is_some()));
    assert!(r_tokens.iter().any(|t| t.name == agent.name && t.revoked_at.is_some()));

    // Issue fresh owner & project agent tokens to confirm all data survived intact.
    let (_, r_owner) = create_owner(&restored, "owner-restored");
    assert!(r_owner.is_owner());
    let r_agent = create_project_agent(
        &restored,
        "agent-restored",
        &[
            "project:proj-a",
            "memory:read",
            "memory:write",
            "commitments:read",
            "commitments:write",
            "review:manage",
        ],
        None,
    );

    let ev = restored
        .handoff(
            &r_agent,
            "get_evidence",
            &json!({ "project_id": "proj-a", "material_id": mat["material_id"] }),
        )
        .unwrap();
    assert_eq!(ev["turn"]["user"], "Remember the launch date");
    assert_eq!(ev["items"][0]["statement"], "Launch on Tuesday");
    assert_eq!(ev["items"][0]["reported_statement"], "Launch on Monday");

    let todos = restored
        .handoff(&r_agent, "list_todos", &json!({ "project_id": "proj-a" }))
        .unwrap();
    assert_eq!(todos["count"], 1);

    // Idempotent replay of exact same report returns duplicate: true for original source owner via fresh owner token.
    let replay_owner = restored
        .handoff(
            &r_owner,
            "get_evidence",
            &json!({ "project_id": "proj-a", "material_id": mat["material_id"] }),
        )
        .unwrap();
    assert_eq!(replay_owner["material_id"], mat["material_id"]);
}

#[test]
fn backup_rejects_plaintext_secrets_and_restore_refuses_corrupt_or_existing_target() {
    let root = temp_dir("recovery-neg");
    let _cleanup = Cleanup(root.clone());
    let src_dir = root.join("src");
    let backup_dir = root.join("backups");

    let src = Store::open(&src_dir, false).unwrap();
    src.ensure_instance_id().unwrap();

    // Plaintext api_key in llm.config must be rejected.
    src.set_kv(
        store::KV_LLM_CONFIG,
        r#"{"provider":"openai","model":"gpt-4o-mini","api_key":"sk-live-leak"}"#,
    )
    .unwrap();
    assert!(recovery::create_backup(&src, &backup_dir).is_err());

    // Plaintext api_key in llm.backup_config must also be rejected.
    src.set_kv(store::KV_LLM_CONFIG, "").unwrap();
    src.set_kv(
        store::KV_LLM_BACKUP_CONFIG,
        r#"{"provider":"openai","model":"gpt-4o-mini","api_key":"sk-backup-leak"}"#,
    )
    .unwrap();
    assert!(recovery::create_backup(&src, &backup_dir).is_err());
    src.set_kv(store::KV_LLM_BACKUP_CONFIG, "").unwrap();

    // Nested secret in semantic.config.v1 must also be rejected.
    src.set_kv(store::KV_LLM_CONFIG, "").unwrap();
    src.set_kv(
        "semantic.config.v1",
        r#"{"embedding":{"api_key":"sk-embed-leak"}}"#,
    )
    .unwrap();
    assert!(recovery::create_backup(&src, &backup_dir).is_err());

    // Sync secret key in app_kv must be rejected.
    src.set_kv("semantic.config.v1", "").unwrap();
    src.set_kv("sync_secret.peer1", "tok-leak").unwrap();
    assert!(recovery::create_backup(&src, &backup_dir).is_err());

    // Clean secrets and create valid backup.
    src.set_kv("sync_secret.peer1", "").unwrap();
    let manifest = recovery::create_backup(&src, &backup_dir).unwrap();

    // Existing destination must be rejected without touching contents.
    let existing = root.join("existing");
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("keep.txt"), "do-not-delete").unwrap();
    assert!(recovery::restore_snapshot(Path::new(&manifest.path), &existing).is_err());
    assert_eq!(
        fs::read_to_string(existing.join("keep.txt")).unwrap(),
        "do-not-delete"
    );

    // Corrupt snapshot must fail verify & restore without creating destination dir.
    let corrupt_path = backup_dir.join("corrupt.sqlite3");
    fs::write(&corrupt_path, b"not a valid sqlite database at all").unwrap();
    let bad_dst = root.join("should-not-exist");
    assert!(recovery::verify_backup(&corrupt_path).is_err());
    assert!(recovery::restore_snapshot(&corrupt_path, &bad_dst).is_err());
    assert!(!bad_dst.exists());

    // Checksum mismatch in sidecar must fail verify & restore without creating destination dir.
    let tampered_sidecar = Path::new(&manifest.path).with_extension("meta.json");
    let mut bad_manifest = manifest.clone();
    bad_manifest.sha256 = "0".repeat(64);
    fs::write(
        &tampered_sidecar,
        serde_json::to_vec(&bad_manifest).unwrap(),
    )
    .unwrap();
    let bad_dst2 = root.join("should-not-exist-2");
    assert!(recovery::verify_backup(Path::new(&manifest.path)).is_err());
    assert!(recovery::restore_snapshot(Path::new(&manifest.path), &bad_dst2).is_err());
    assert!(!bad_dst2.exists());
}

// ---------------------------------------------------------------------------
// 2. Ops: health, audit, devices, listening pause, voiceprint
// ---------------------------------------------------------------------------

#[test]
fn health_alerts_versioned_ack_snooze_and_resolution() {
    let root = temp_dir("ops-health");
    let _cleanup = Cleanup(root.clone());
    let s = Store::open(&root, false).unwrap();

    let active = ops::evaluate_health(&s, true, 2, Some("timeout"), false).unwrap();
    assert_eq!(active.len(), 4);

    let db_alert = active.iter().find(|a| a.id == "db_integrity").unwrap();
    assert_eq!(db_alert.version, 1);
    assert_eq!(db_alert.status, "active");

    // Stale version fails.
    assert!(ops::respond_health_alert(&s, "db_integrity", 99, "ack", None).is_err());

    // Valid ack bumps version.
    let acked = ops::respond_health_alert(&s, "db_integrity", 1, "ack", None).unwrap();
    assert_eq!(acked.status, "acked");
    assert_eq!(acked.version, 2);

    // Snooze bumps version and sets snoozed_until.
    let snoozed = ops::respond_health_alert(&s, "low_power", 1, "snooze", Some(30)).unwrap();
    assert_eq!(snoozed.status, "snoozed");
    assert!(snoozed.snoozed_until.is_some());
    assert_eq!(snoozed.version, 2);

    // Clear all signals -> all alerts resolved.
    let remaining = ops::evaluate_health(&s, false, 0, None, true).unwrap();
    assert!(remaining.is_empty());

    let all = ops::list_health_alerts(&s, true).unwrap();
    assert_eq!(all.len(), 4);
    assert!(all.iter().all(|a| a.status == "resolved"));
}

#[test]
fn audit_log_devices_and_listening_pause() {
    let root = temp_dir("ops-basic");
    let _cleanup = Cleanup(root.clone());
    let s = Store::open(&root, false).unwrap();

    // Audit pagination (newest first).
    ops::append_audit_log(&s, "owner", "create", "tok-1", "d1").unwrap();
    ops::append_audit_log(&s, "owner", "revoke", "tok-1", "d2").unwrap();
    ops::append_audit_log(&s, "owner", "backup", "snap-1", "d3").unwrap();
    let page1 = ops::list_audit_log(&s, 2, 0).unwrap();
    let page2 = ops::list_audit_log(&s, 2, 2).unwrap();
    assert_eq!(page1.len(), 2);
    assert_eq!(page1[0].action, "backup");
    assert_eq!(page1[1].action, "revoke");
    assert_eq!(page2.len(), 1);
    assert_eq!(page2[0].action, "create");

    // Devices.
    assert!(!ops::is_device_allowed(&s, "dev-1"));
    let d = ops::register_device(&s, "dev-1", "Pixel Mic", "device", "phone-pixel").unwrap();
    assert_eq!(d.status, "active");
    assert_eq!(ops::list_devices(&s).unwrap().len(), 1);
    assert!(ops::is_device_allowed(&s, "dev-1"));
    assert!(ops::is_device_allowed(&s, "phone-pixel"));
    let renamed = ops::rename_device(&s, "dev-1", "  客厅麦克风  ").unwrap().unwrap();
    assert_eq!(renamed.name, "客厅麦克风");
    assert!(ops::rename_device(&s, "dev-1", "   ").is_err());
    assert!(ops::rename_device(&s, "dev-missing", "X").unwrap().is_none());
    // Paired mobile_client device rename updates token display_name.
    {
        let conn = Connection::open(&s.db_path).unwrap();
        let tid = s
            .create_token_with_sources("pair-tok-1", "raw-pair-tok-1", &["owner"], "mobile", "pair-link:mobile_client", "Old Phone", None)
            .unwrap();
        let created_at: String = conn
            .query_row("SELECT created_at FROM tokens WHERE id = ?1", params![tid], |r| r.get(0))
            .unwrap();
        conn.execute(
            "INSERT INTO pairing_links(id, secret_hash, instance_id, purpose, name, display_name, scopes_json, expires_at, created_at, claimed_at, claimed_token_id)
             VALUES (?1, ?2, 'inst-1', 'mobile_client', 'pair-tok-1', 'Old Phone', '[\"owner\"]', ?3, ?3, ?3, ?4)",
            params!["lnk1", store::hash_token("sec-1"), created_at, tid],
        )
        .unwrap();
    }
    let pair_renamed = ops::rename_device(&s, "pair:lnk1", "小米 17 Ultra").unwrap().unwrap();
    assert_eq!(pair_renamed.name, "小米 17 Ultra");
    assert!(ops::rename_device(&s, "pair:missing", "X").unwrap().is_none());
    assert!(ops::remove_device(&s, "dev-1").unwrap());
    assert_eq!(ops::list_devices(&s).unwrap()[0].status, "removed");
    assert!(!ops::is_device_allowed(&s, "dev-1"));
    assert!(!ops::is_device_allowed(&s, "phone-pixel"));

    // Listening pause persistence across reopen.
    let st0 = ops::get_listening_status(&s).unwrap();
    assert!(!st0.paused);
    let st1 = ops::set_listening_paused(&s, true, Some("private meeting")).unwrap();
    assert!(st1.paused);
    assert_eq!(st1.reason.as_deref(), Some("private meeting"));
    drop(s);

    let s2 = Store::open(&root, false).unwrap();
    let st2 = ops::get_listening_status(&s2).unwrap();
    assert!(st2.paused);
    assert_eq!(st2.reason.as_deref(), Some("private meeting"));
    let st3 = ops::set_listening_paused(&s2, false, None).unwrap();
    assert!(!st3.paused);
    assert!(st3.reason.is_none());
}

struct MockVoiceprintProvider {
    loaded: std::sync::atomic::AtomicBool,
}

impl ops::VoiceprintProvider for MockVoiceprintProvider {
    fn name(&self) -> &str {
        "mock-vp"
    }
    fn is_available(&self) -> bool {
        true
    }
    fn is_loaded(&self) -> bool {
        self.loaded.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn unload(&self) {
        self.loaded
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }
    fn asset_bytes(&self) -> u64 {
        1024
    }
    fn enroll_pcm(&self, pcm_s16le: &[u8]) -> Result<Vec<f32>, String> {
        self.loaded
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let mean = if pcm_s16le.is_empty() {
            0.0
        } else {
            pcm_s16le.iter().map(|b| *b as f32).sum::<f32>() / pcm_s16le.len() as f32
        };
        Ok(vec![mean, 1.0])
    }
    fn identify_pcm(
        &self,
        pcm_s16le: &[u8],
        profiles: &[(String, Vec<f32>)],
    ) -> Result<Option<(String, f32)>, String> {
        let probe = self.enroll_pcm(pcm_s16le)?;
        let best = profiles
            .iter()
            .map(|(label, emb)| {
                let dist = (probe[0] - emb[0]).abs();
                let score = 1.0 / (1.0 + dist);
                (label.clone(), score)
            })
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap());
        Ok(best)
    }
}

#[test]
fn voiceprint_uninstalled_and_mock_lifecycle_with_pending_review() {
    let root = temp_dir("ops-vp");
    let _cleanup = Cleanup(root.clone());
    let s = Store::open(&root, false).unwrap();

    // Uninstalled provider reports honest missing_dependency.
    let uninstalled = ops::UninstalledVoiceprintProvider;
    assert!(!ops::VoiceprintProvider::is_available(&uninstalled));
    assert!(!ops::VoiceprintProvider::is_loaded(&uninstalled));
    assert_eq!(ops::VoiceprintProvider::asset_bytes(&uninstalled), 0);
    let err = ops::enroll_voiceprint(&s, &uninstalled, "alice", &[1, 2, 3, 4]).unwrap_err();
    assert!(err.to_string().contains("missing_dependency"));
    let id_err = ops::VoiceprintProvider::identify_pcm(&uninstalled, &[1, 2], &[]).unwrap_err();
    assert!(id_err.contains("missing_dependency"));

    // Mock provider enroll / identify / forget.
    let mock = MockVoiceprintProvider {
        loaded: std::sync::atomic::AtomicBool::new(false),
    };
    let alice = ops::enroll_voiceprint(&s, &mock, "alice", &[10, 10, 10]).unwrap();
    assert_eq!(alice.label, "alice");
    assert_eq!(alice.embedding_dim, 2);
    assert!(ops::VoiceprintProvider::is_loaded(&mock));
    ops::VoiceprintProvider::unload(&mock);
    assert!(!ops::VoiceprintProvider::is_loaded(&mock));

    let profiles = ops::list_voiceprint_profiles(&s).unwrap();
    assert_eq!(profiles.len(), 1);
    let profile_json = serde_json::to_string(&profiles[0]).unwrap();
    assert!(!profile_json.contains("embedding_json"));

    let embs = ops::load_voiceprint_embeddings(&s).unwrap();
    let matched = ops::VoiceprintProvider::identify_pcm(&mock, &[11, 11, 11], &embs)
        .unwrap()
        .unwrap();
    assert_eq!(matched.0, "alice");
    assert!(matched.1 > 0.4);
    let db = rusqlite::Connection::open(&s.db_path).unwrap();
    db.execute("UPDATE voiceprint_profiles SET provider='other', embedding_json='[0]'", []).unwrap();
    let key = ops::VoiceprintProvider::model_key(&mock);
    assert_eq!(ops::matching_voiceprints(&s, &mock, &key).unwrap(), embs);
    ops::VoiceprintProvider::unload(&mock);
    assert_eq!(ops::matching_voiceprints(&s, &mock, &key).unwrap(), embs);
    assert!(!ops::VoiceprintProvider::is_loaded(&mock));

    assert!(ops::forget_voiceprint(&s, "alice").unwrap());
    assert!(ops::list_voiceprint_profiles(&s).unwrap().is_empty());

    // Pending voiceprints confirm & reject.
    let now = Utc::now();
    let seg_id = s
        .insert_segment("mic", "mic", now, now, Some("zh"), "你好世界")
        .unwrap();
    let p_confirm = ops::create_pending_voiceprint(&s, Some(seg_id), "alice?", Some(0.88)).unwrap();
    let p_reject = ops::create_pending_voiceprint(&s, None, "bob?", Some(0.41)).unwrap();
    assert_eq!(ops::list_pending_voiceprints(&s, false).unwrap().len(), 2);

    let confirmed =
        ops::resolve_pending_voiceprint(&s, &p_confirm.id, "confirm", Some("alice")).unwrap();
    assert_eq!(confirmed.status, "confirmed");
    assert_eq!(confirmed.resolved_label.as_deref(), Some("alice"));

    // Double resolve conflicts.
    assert!(ops::resolve_pending_voiceprint(&s, &p_confirm.id, "reject", None).is_err());

    // Segment speaker_label and speaker_confirmed updated.
    let conn = Connection::open(&s.db_path).unwrap();
    let (label, flag): (Option<String>, i64) = conn
        .query_row(
            "SELECT speaker_label, speaker_confirmed FROM segments WHERE id = ?",
            params![seg_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(label.as_deref(), Some("alice"));
    assert_eq!(flag, 1);

    let rejected = ops::resolve_pending_voiceprint(&s, &p_reject.id, "reject", None).unwrap();
    assert_eq!(rejected.status, "rejected");
    assert!(ops::list_pending_voiceprints(&s, false).unwrap().is_empty());
}

#[test]
fn recovery_full_roundtrip_preserves_edits_projects_receipts_and_queue() {
    let root = temp_dir("recovery-roundtrip");
    let _cleanup = Cleanup(root.clone());
    let src_dir = root.join("src");
    let backup_dir = root.join("backups");
    let dst_dir = root.join("restored");

    let src = Store::open(&src_dir, false).unwrap();
    let instance_id = src.ensure_instance_id().unwrap();
    let (_, owner) = create_owner(&src, "owner-rt");
    let agent = create_project_agent(
        &src,
        "agent-rt",
        &[
            "project:proj-rt",
            "memory:read",
            "memory:write",
            "commitments:read",
            "commitments:write",
        ],
        Some(vec!["agent:2".to_string()]),
    );

    // Project + alias binding + manual_notes.
    src.with_conn(|conn| {
        memobaton_core::projects::upsert_project(
            conn,
            &owner,
            "proj-rt",
            "Recovery Test Project",
            Some("active"),
            Some("Keep this manual project note intact"),
        )
        .map_err(|e| store::StoreError::Io(format!("{e:?}")))?;
        memobaton_core::projects::add_binding(
            conn,
            &owner,
            "proj-rt",
            "alias",
            "memophin-rt-alias",
            "",
            true,
        )
        .map_err(|e| store::StoreError::Io(format!("{e:?}")))?;
        Ok(())
    })
    .unwrap();
    memobaton_core::project_organizer::update_manual_notes(
        &src,
        "proj-rt",
        "Keep this manual project note intact",
    )
    .unwrap();

    // Memory + manual edit revision via handoff update_memory.
    let mem_id = src
        .insert_memory("mic", "mic", "summary", "Initial summary", Some("S"), Utc::now())
        .unwrap();
    src.handoff(
        &owner,
        "update_memory",
        &json!({
            "memory_id": format!("m:{mem_id}"),
            "version": 0,
            "text": "Manually edited summary",
            "reason": "fix wording"
        }),
    )
    .unwrap();

    // Raw dialogue + fact + correction + todo.
    let report_args = json!({
        "project_id": "proj-rt",
        "session_id": "sess-rt",
        "message_id": "msg-rt-1",
        "turn": { "source": "original", "user": "Save this original user line", "reply": "Saved." },
        "items": [{ "type": "decision", "topic_key": "db", "statement": "Use SQLite v1" }]
    });
    let mat = src.handoff(&agent, "report", &report_args).unwrap();
    let fact_id = mat["fact_ids"][0].as_str().unwrap();
    src.handoff(
        &agent,
        "update_fact",
        &json!({
            "project_id": "proj-rt",
            "fact_id": fact_id,
            "version": 0,
            "statement": "Use SQLite WAL mode",
            "reason": "concurrency fix"
        }),
    )
    .unwrap();
    src.handoff(
        &agent,
        "create_todo",
        &json!({
            "project_id": "proj-rt",
            "session_id": "sess-rt",
            "message_id": "todo-rt-1",
            "title": "Test restored todo",
            "material_id": mat["material_id"]
        }),
    )
    .unwrap();

    // Audio recording receipt + queue metadata.
    let rec_outcome = src
        .commit_recording(
            "phone-rt",
            "rec-uuid-001",
            "sha256-rec-001",
            "rec-001.wav",
            Utc::now(),
            &vec![0; 112_000],
        )
        .unwrap();
    assert!(matches!(
        rec_outcome,
        store::SaveRecordingOutcome::Saved { .. }
    ));

    // Place host secret files that must NEVER be copied into backup or restore.
    write_fake_secret_dir(&src_dir, ".secrets", "llm-key", "SECRET_LLM_NEVER_COPY");
    write_fake_secret_dir(
        &src_dir,
        ".sync_secrets",
        "peer-rt",
        "SECRET_SYNC_NEVER_COPY",
    );

    let manifest = recovery::create_backup(&src, &backup_dir).unwrap();
    assert!(!manifest.secrets_included);
    assert_eq!(manifest.counts.agent_materials, 1);
    assert_eq!(manifest.counts.agent_todos, 1);
    assert_eq!(manifest.counts.agent_fact_edits, 1);
    assert_eq!(manifest.counts.memory_edits, 1);
    assert_eq!(manifest.counts.projects, 1);
    assert_eq!(manifest.counts.project_bindings, 1);
    assert_eq!(manifest.counts.audio, 1);
    assert_eq!(manifest.counts.recording_receipts, 1);
    assert_eq!(manifest.counts.audio_transcription_queue, 1);
    assert_eq!(manifest.counts.tokens, 2);

    // Ensure raw secret strings never appear in backup file or sidecar.
    let snap_bytes = fs::read(&manifest.path).unwrap();
    let sidecar_bytes = fs::read(Path::new(&manifest.path).with_extension("meta.json")).unwrap();
    for secret in [b"SECRET_LLM_NEVER_COPY".as_slice(), b"SECRET_SYNC_NEVER_COPY".as_slice()] {
        assert!(!snap_bytes.windows(secret.len()).any(|w| w == secret));
        assert!(!sidecar_bytes.windows(secret.len()).any(|w| w == secret));
    }

    let rr = recovery::restore_snapshot(Path::new(&manifest.path), &dst_dir).unwrap();
    assert!(!rr.secrets_restored);
    assert!(rr.reauth_required);
    assert!(!rr.reauth_notes.is_empty());
    assert_eq!(rr.instance_id, instance_id);
    assert_eq!(rr.counts, manifest.counts);
    assert!(!dst_dir.join(".secrets").exists());
    assert!(!dst_dir.join(".sync_secrets").exists());

    // Open restored store: pre-restore tokens MUST be revoked, metadata rows preserved!
    let restored = Store::open(&dst_dir, false).unwrap();
    assert_eq!(restored.instance_id().unwrap(), instance_id);
    assert!(restored.principal_by_id(agent.id).unwrap().is_none());
    let r_toks = restored.list_tokens().unwrap();
    let r_agent_meta = r_toks.iter().find(|t| t.id == agent.id).unwrap();
    assert!(r_agent_meta.revoked_at.is_some());
    assert_eq!(r_agent_meta.scopes, agent.scopes);
    assert_eq!(
        r_agent_meta.allowed_sources,
        Some(vec!["agent:2".to_string()])
    );
    let r_owner_meta = r_toks.iter().find(|t| t.id == owner.id).unwrap();
    assert!(r_owner_meta.revoked_at.is_some());

    // Issue fresh owner token to inspect all preserved records.
    let (_, r_owner) = create_owner(&restored, "owner-rt-restored");

    // Project, manual_notes, and alias binding preserved.
    let r_proj = restored
        .with_conn(|conn| {
            memobaton_core::projects::get_project(conn, &r_owner, "proj-rt")
                .map_err(|e| store::StoreError::Io(format!("{e:?}")))
        })
        .unwrap()
        .unwrap();
    assert_eq!(r_proj.display_name, "Recovery Test Project");
    assert_eq!(r_proj.manual_notes, "Keep this manual project note intact");
    assert!(r_proj.bindings.iter().any(|b| b.kind == "alias" && b.value == "memophin-rt-alias"));

    // Memory edit history preserved.
    let mem_hist = restored
        .handoff(
            &r_owner,
            "memory_history",
            &json!({ "memory_id": format!("m:{mem_id}") }),
        )
        .unwrap();
    assert_eq!(mem_hist["edits"].as_array().unwrap().len(), 1);
    assert_eq!(mem_hist["current"]["text"], "Manually edited summary");

    // Raw material, correction, and todo preserved.
    let ev = restored
        .handoff(
            &r_owner,
            "get_evidence",
            &json!({ "project_id": "proj-rt", "material_id": mat["material_id"] }),
        )
        .unwrap();
    assert_eq!(ev["turn"]["user"], "Save this original user line");
    assert_eq!(ev["items"][0]["statement"], "Use SQLite WAL mode");
    assert_eq!(ev["items"][0]["reported_statement"], "Use SQLite v1");

    let todos = restored
        .handoff(&r_owner, "list_todos", &json!({ "project_id": "proj-rt" }))
        .unwrap();
    assert_eq!(todos["count"], 1);

    // Recording receipt & queue metadata preserved; duplicate replay is idempotent.
    assert_eq!(
        restored.recording_receipt("phone-rt", "rec-uuid-001").unwrap(),
        Some("sha256-rec-001".to_string())
    );
    let rec_dup = restored
        .commit_recording(
            "phone-rt",
            "rec-uuid-001",
            "sha256-rec-001",
            "rec-001.wav",
            Utc::now(),
            &vec![0; 112_000],
        )
        .unwrap();
    assert!(matches!(rec_dup, store::SaveRecordingOutcome::Duplicate));
    let queue_count: i64 = restored
        .with_conn(|conn| {
            conn.query_row("SELECT COUNT(*) FROM audio_transcription_queue", [], |r| r.get(0))
                .map_err(|e| store::StoreError::Sqlite(e.to_string()))
        })
        .unwrap();
    assert_eq!(queue_count, 1);
}

#[test]
fn recovery_rejects_truncated_random_secret_tokens_and_tampered_backup() {
    let root = temp_dir("recovery-hardening");
    let _cleanup = Cleanup(root.clone());
    let src_dir = root.join("src");
    let backup_dir = root.join("backups");
    let existing = root.join("existing");
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("sentinel.txt"), "UNTAMPERED").unwrap();

    let src = Store::open(&src_dir, false).unwrap();
    src.ensure_instance_id().unwrap();
    let manifest = recovery::create_backup(&src, &backup_dir).unwrap();
    let valid_bytes = fs::read(&manifest.path).unwrap();

    // 1. Empty file.
    let empty_path = backup_dir.join("empty.sqlite3");
    fs::write(&empty_path, b"").unwrap();
    let d1 = root.join("dst-empty");
    assert!(recovery::verify_backup(&empty_path).is_err());
    assert!(recovery::restore_snapshot(&empty_path, &d1).is_err());
    assert!(!d1.exists());

    // 2. Truncated valid SQLite snapshot.
    let trunc_path = backup_dir.join("truncated.sqlite3");
    fs::write(&trunc_path, &valid_bytes[..valid_bytes.len() / 2]).unwrap();
    let d2 = root.join("dst-trunc");
    assert!(recovery::verify_backup(&trunc_path).is_err());
    assert!(recovery::restore_snapshot(&trunc_path, &d2).is_err());
    assert!(!d2.exists());

    // 3. Random garbage bytes.
    let rand_path = backup_dir.join("random.sqlite3");
    fs::write(&rand_path, vec![0xABu8; 4096]).unwrap();
    let d3 = root.join("dst-rand");
    assert!(recovery::verify_backup(&rand_path).is_err());
    assert!(recovery::restore_snapshot(&rand_path, &d3).is_err());
    assert!(!d3.exists());

    // 4. Single-byte flip on a copied snapshot with sidecar (SHA-256 mismatch).
    let flip_path = backup_dir.join("flipped.sqlite3");
    let mut flipped = valid_bytes.clone();
    let idx = flipped.len() - 10;
    flipped[idx] ^= 0xFF;
    fs::write(&flip_path, &flipped).unwrap();
    fs::write(
        flip_path.with_extension("meta.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let d4 = root.join("dst-flip");
    assert!(recovery::verify_backup(&flip_path).is_err());
    assert!(recovery::restore_snapshot(&flip_path, &d4).is_err());
    assert!(!d4.exists());

    // 5. Plaintext tokens.secret rejected on BOTH create_backup and verify/restore.
    let conn = Connection::open(&src.db_path).unwrap();
    conn.execute(
        "INSERT INTO tokens(name, hash, scopes, created_at, secret) VALUES ('leak', 'hash-leak', 'owner', '2026-01-01T00:00:00Z', 'lk_plaintext_leak')",
        [],
    )
    .unwrap();
    drop(conn);
    assert!(recovery::create_backup(&src, &backup_dir).is_err());
    let d5 = root.join("dst-secret-tok");
    assert!(recovery::verify_backup(&src.db_path).is_err());
    assert!(recovery::restore_snapshot(&src.db_path, &d5).is_err());
    assert!(!d5.exists());

    // 6. Existing target directory completely untouched on every failure.
    assert!(recovery::restore_snapshot(Path::new(&manifest.path), &existing).is_err());
    assert_eq!(
        fs::read_to_string(existing.join("sentinel.txt")).unwrap(),
        "UNTAMPERED"
    );
}

#[test]
fn local_pair_with_unrelated_credentials_keeps_existing_authorizations() {
    let root = temp_dir("pair-existing");
    let _cleanup = Cleanup(root.clone());
    let store = Store::open(&root, false).unwrap();
    let first = store.pair_local(None, None).unwrap();
    let other = store
        .pair_local(Some("unknown-console"), Some("unknown-recording"))
        .unwrap();
    assert_eq!(first.instance_id, other.instance_id);
    assert!(first.recording_token != other.recording_token);
    for pair in [first, other] {
        assert!(store
            .verify_token(&pair.console_token)
            .unwrap()
            .unwrap()
            .is_owner());
        let recorder = store.verify_token(&pair.recording_token).unwrap().unwrap();
        assert!(recorder.has_scope("transcript:write"));
        assert!(!recorder.is_owner());
    }
}

#[test]
fn recovery_restart_and_reinit_preserves_identity_and_data() {
    let root = temp_dir("recovery-reinit");
    let _cleanup = Cleanup(root.clone());
    let data_dir = root.join("data");

    let (instance_id, console_tok, rec_tok) = {
        let s = Store::open(&data_dir, false).unwrap();
        let paired = s.pair_local(None, None).unwrap();
        let owner = s.verify_token(&paired.console_token).unwrap().unwrap();
        s.handoff(
            &owner,
            "report",
            &json!({
                "project_id": "proj-keep",
                "session_id": "s1",
                "message_id": "m1",
                "turn": { "source": "original", "user": "Survive restart", "reply": "Yes" }
            }),
        )
        .unwrap();
        (paired.instance_id, paired.console_token, paired.recording_token)
    };

    // Reopen same data_dir and re-run pair_local with existing tokens.
    let s2 = Store::open(&data_dir, false).unwrap();
    let paired2 = s2.pair_local(Some(&console_tok), Some(&rec_tok)).unwrap();
    assert_eq!(paired2.instance_id, instance_id);
    assert_eq!(paired2.console_token, console_tok);
    assert_eq!(paired2.recording_token, rec_tok);
    let owner2 = s2.verify_token(&paired2.console_token).unwrap().unwrap();
    let recall = s2
        .handoff(
            &owner2,
            "recall",
            &json!({ "project_id": "proj-keep", "mode": "recent" }),
        )
        .unwrap();
    assert_eq!(recall["items"].as_array().unwrap().len(), 1);
    assert_eq!(recall["items"][0]["turn"]["user"], "Survive restart");
}

#[test]
fn p0_2_restore_revokes_all_tokens_and_open_pairing_links_and_pair_local_reissues_cleanly() {
    let root = temp_dir("p0-2-revoke-on-restore");
    let _cleanup = Cleanup(root.clone());
    let src_dir = root.join("src");
    let backup_dir = root.join("backups");
    let dst_dir = root.join("restored");

    let src = Store::open(&src_dir, false).unwrap();
    let paired = src.pair_local(None, None).unwrap();
    let active_agent_tok = store::mint_token();
    src.create_token_with_sources(
        "agent-keep-meta",
        &active_agent_tok,
        &["project:proj-1", "memory:read"],
        "codex",
        "test",
        "Agent Keep Meta",
        Some(vec!["agent:99".into()]),
    )
    .unwrap();
    let revoked_later_tok = store::mint_token();
    src.insert_token("revoked-after-backup", &revoked_later_tok, &["memory:read"], "cli")
        .unwrap();

    // Seed an open unclaimed pairing link.
    let now_iso = store::to_iso(Utc::now());
    let exp_iso = store::to_iso(Utc::now() + chrono::Duration::hours(1));
    src.with_conn(|conn| {
        conn.execute(
            "INSERT INTO pairing_links(id, secret_hash, instance_id, purpose, name, display_name, scopes_json, expires_at, created_at)
             VALUES ('pl-open-1', 'hash-open-1', ?1, 'device_record', 'dev', 'Dev', '[\"transcript:write\"]', ?2, ?3)",
            params![paired.instance_id, exp_iso, now_iso],
        )
        .map_err(|e| store::StoreError::Sqlite(e.to_string()))
    })
    .unwrap();

    let manifest = recovery::create_backup(&src, &backup_dir).unwrap();
    // Simulate post-backup revocation on source.
    assert!(src.revoke_token("revoked-after-backup").unwrap());

    recovery::restore_snapshot(Path::new(&manifest.path), &dst_dir).unwrap();
    let restored = Store::open(&dst_dir, false).unwrap();

    // Every pre-restore token MUST fail verification (both active-at-backup and revoked-after-backup).
    assert!(restored.verify_token(&paired.console_token).unwrap().is_none());
    assert!(restored.verify_token(&paired.recording_token).unwrap().is_none());
    assert!(restored.verify_token(&active_agent_tok).unwrap().is_none());
    assert!(restored.verify_token(&revoked_later_tok).unwrap().is_none());

    // Open pairing link MUST be cancelled on restore.
    let cancelled_at: Option<String> = restored
        .with_conn(|conn| {
            conn.query_row(
                "SELECT cancelled_at FROM pairing_links WHERE id = 'pl-open-1'",
                [],
                |r| r.get(0),
            )
            .map_err(|e| store::StoreError::Sqlite(e.to_string()))
        })
        .unwrap();
    assert!(cancelled_at.as_deref().is_some_and(|s| !s.is_empty()));

    // All token metadata & token.sources.* remain intact.
    let toks = restored.list_tokens().unwrap();
    let meta = toks.iter().find(|t| t.name == "agent-keep-meta").unwrap();
    assert!(meta.revoked_at.is_some());
    assert_eq!(meta.allowed_sources, Some(vec!["agent:99".into()]));

    // pair_local with stale pre-restore tokens reissues brand-new tokens reusing desktop-console & recorder-local rows.
    let repaired = restored
        .pair_local(Some(&paired.console_token), Some(&paired.recording_token))
        .unwrap();
    assert_ne!(repaired.console_token, paired.console_token);
    assert_ne!(repaired.recording_token, paired.recording_token);
    assert!(restored.verify_token(&paired.console_token).unwrap().is_none());
    assert!(restored.verify_token(&paired.recording_token).unwrap().is_none());
    let new_console = restored.verify_token(&repaired.console_token).unwrap().unwrap();
    assert_eq!(new_console.name, "desktop-console");
    assert!(new_console.is_owner());
    let new_rec = restored.verify_token(&repaired.recording_token).unwrap().unwrap();
    assert_eq!(new_rec.name, "recorder-local");
    assert!(new_rec.has_scope("transcript:write"));
}

#[test]
fn voiceprint_device_samples_are_private_validated_and_persistent() {
    let root = temp_dir("device-sample");
    let _cleanup = Cleanup(root.clone());
    let s = Store::open(&root, false).unwrap();
    let pcm = [0, 8, 0, 248].repeat(24_000);
    for bad in [
        pcm[..95_998].to_vec(),
        vec![0; 96_000],
        vec![32; 96_000],
        vec![0; 96_001],
        vec![0; 120 * 32_000 + 2],
    ] {
        let err = ops::save_pending_voice_sample(&s, "agent:4", "phone", &bad).unwrap_err();
        assert!(matches!(err, store::StoreError::Io(m) if m.starts_with("invalid_audio:")));
    }
    assert!(ops::save_pending_voice_sample(&s, " ", "phone", &pcm).is_err());
    assert!(ops::list_pending_voiceprints(&s, true).unwrap().is_empty());
    let row = ops::save_pending_voice_sample(&s, "agent:4", "phone", &pcm).unwrap();
    assert_eq!(row.source.as_deref(), Some("agent:4"));
    assert_eq!(row.device_kind.as_deref(), Some("phone"));
    assert_eq!(row.duration_ms, Some(3000));
    assert!(row.segment_id.is_none());
    assert!(!serde_json::to_string(&row).unwrap().contains("pcm"));
    drop(s);
    let s = Store::open(&root, false).unwrap();
    assert_eq!(
        ops::list_pending_voiceprints(&s, false).unwrap(),
        [row.clone()]
    );
    let db = Connection::open(&s.db_path).unwrap();
    for table in ["audio", "segments", "memories", "audio_transcription_queue"] {
        let count: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
    let err = ops::resolve_pending_voiceprint(&s, &row.id, "confirm", Some("alice")).unwrap_err();
    assert!(err.to_string().contains("missing_dependency"));
    assert_eq!(
        ops::pending_voice_sample_pcm(&s, &row.id).unwrap().as_ref(),
        Some(&pcm)
    );
    let rejected = ops::resolve_pending_voiceprint(&s, &row.id, "reject", None).unwrap();
    assert_eq!(rejected.status, "rejected");
    assert!(ops::pending_voice_sample_pcm(&s, &row.id)
        .unwrap()
        .is_none());
    assert_eq!(ops::list_pending_voiceprints(&s, true).unwrap(), [rejected]);
    let remaining: i64 = db
        .query_row("SELECT count(pcm) FROM pending_voice_samples", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(remaining, 0);
}

#[test]
fn voiceprint_device_confirmation_is_atomic_and_replacement_is_explicit() {
    let root = temp_dir("device-confirm");
    let _cleanup = Cleanup(root.clone());
    let s = Store::open(&root, false).unwrap();
    let mock = MockVoiceprintProvider {
        loaded: std::sync::atomic::AtomicBool::new(false),
    };
    let pcm = [0, 8, 0, 248].repeat(24_000);
    let row = ops::save_pending_voice_sample(&s, "mic:4", "desktop", &pcm).unwrap();
    let confirm = |id: &str, label: &str, replace: Option<&str>| {
        ops::resolve_pending_with_provider(&s, id, "confirm", Some(label), &mock, replace)
    };
    assert!(confirm(&row.id, " ", None).is_err());
    assert!(confirm(&row.id, "alice", Some("no-such-id")).is_err());
    // Simulate failure after consuming the PCM, before writing the embedding.
    let db = Connection::open(&s.db_path).unwrap();
    db.execute_batch("CREATE TRIGGER force_error BEFORE INSERT ON voiceprint_profiles BEGIN SELECT RAISE(ABORT, 'fail'); END;").unwrap();
    assert!(confirm(&row.id, "alice", None).is_err());
    assert_eq!(
        ops::list_pending_voiceprints(&s, false).unwrap(),
        [row.clone()]
    );
    assert_eq!(
        ops::pending_voice_sample_pcm(&s, &row.id).unwrap().as_ref(),
        Some(&pcm)
    );
    db.execute_batch("DROP TRIGGER force_error").unwrap();
    let confirmed = confirm(&row.id, " alice ", None).unwrap();
    assert_eq!(confirmed.status, "confirmed");
    assert_eq!(confirmed.resolved_label.as_deref(), Some("alice"));
    assert_eq!(confirmed.source, row.source);
    assert!(confirm(&row.id, "bob", None).is_err());
    assert!(ops::pending_voice_sample_pcm(&s, &row.id)
        .unwrap()
        .is_none());
    let old = ops::list_voiceprint_profiles(&s).unwrap().pop().unwrap();
    let previous = ops::load_voiceprint_embeddings(&s).unwrap();
    assert!(old.has_sample);
    assert_eq!(old.source, row.source);
    assert_eq!(old.device_kind, row.device_kind);
    assert_eq!(
        ops::voiceprint_profile_pcm(&s, &old.id).unwrap().as_ref(),
        Some(&pcm)
    );
    let new_pcm = [10, 10, 20, 20].repeat(24_000);
    let next = ops::save_pending_voice_sample(&s, "mic:5", "desktop", &new_pcm).unwrap();
    for replacement in [None, Some("wrong-id")] {
        assert!(
            matches!(confirm(&next.id, "alice", replacement), Err(store::StoreError::Sqlite(m)) if m.starts_with("conflict:"))
        );
        assert_eq!(ops::load_voiceprint_embeddings(&s).unwrap(), previous);
        assert!(ops::pending_voice_sample_pcm(&s, &next.id)
            .unwrap()
            .is_some());
    }
    db.execute_batch(
        "CREATE TRIGGER fail_replace BEFORE UPDATE ON voiceprint_samples
        BEGIN SELECT RAISE(ABORT, 'fail'); END;",
    )
    .unwrap();
    assert!(confirm(&next.id, "alice", Some(&old.id)).is_err());
    assert_eq!(ops::load_voiceprint_embeddings(&s).unwrap(), previous);
    assert_eq!(
        ops::voiceprint_profile_pcm(&s, &old.id).unwrap().as_ref(),
        Some(&pcm)
    );
    assert_eq!(
        ops::pending_voice_sample_pcm(&s, &next.id)
            .unwrap()
            .as_ref(),
        Some(&new_pcm)
    );
    db.execute_batch("DROP TRIGGER fail_replace").unwrap();
    confirm(&next.id, "alice", Some(&old.id)).unwrap();
    assert_ne!(ops::load_voiceprint_embeddings(&s).unwrap(), previous);
    let profiles = ops::list_voiceprint_profiles(&s).unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].id, old.id);
    assert_eq!(profiles[0].source.as_deref(), Some("mic:5"));
    assert_eq!(
        ops::voiceprint_profile_pcm(&s, &old.id).unwrap(),
        Some(new_pcm)
    );
    let active: i64 = db
        .query_row("SELECT count(*) FROM voiceprint_samples", [], |r| r.get(0))
        .unwrap();
    assert_eq!(active, 1);
    assert!(ops::list_pending_voiceprints(&s, false).unwrap().is_empty());
    let remaining: i64 = db
        .query_row("SELECT count(pcm) FROM pending_voice_samples", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(remaining, 0);
}

#[test]
fn voiceprint_concurrent_confirmations_only_enroll_one_profile() {
    let root = temp_dir("device-race");
    let _cleanup = Cleanup(root.clone());
    let s = Store::open(&root, false).unwrap();
    let pcm = [0, 8, 0, 248].repeat(24_000);
    let row = ops::save_pending_voice_sample(&s, "mic:1", "desktop", &pcm).unwrap();
    let mock = MockVoiceprintProvider {
        loaded: std::sync::atomic::AtomicBool::new(false),
    };
    let barrier = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let callers = ["alice", "bob"].map(|name| {
            let (root, id, provider, barrier) = (&root, &row.id, &mock, &barrier);
            scope.spawn(move || {
                let store = Store::open(root, false);
                barrier.wait();
                let store = store.unwrap();
                ops::resolve_pending_with_provider(
                    &store,
                    id,
                    "confirm",
                    Some(name),
                    provider,
                    None,
                )
            })
        });
        callers.map(|handle| handle.join().unwrap())
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let err = results.iter().find_map(|r| r.as_ref().err()).unwrap();
    assert!(err.to_string().contains("conflict:"));
    let profiles = ops::list_voiceprint_profiles(&s).unwrap();
    assert_eq!(profiles.len(), 1);
    let history = ops::list_pending_voiceprints(&s, true).unwrap();
    assert_eq!(history[0].resolved_label.as_ref(), Some(&profiles[0].label));
    assert!(ops::pending_voice_sample_pcm(&s, &row.id)
        .unwrap()
        .is_none());
}

#[test]
fn voiceprint_profile_sample_retention_and_forget_are_atomic() {
    let root = temp_dir("voiceprint-retain");
    let _cleanup = Cleanup(root.clone());
    let s = Store::open(&root, false).unwrap();
    let mock = MockVoiceprintProvider {
        loaded: std::sync::atomic::AtomicBool::new(false),
    };
    let pcm = [0, 8, 0, 248].repeat(24_000);
    let original = ops::enroll_voiceprint(&s, &mock, "alice", &pcm).unwrap();
    assert!(original.has_sample);
    assert!(original.source.is_none());
    let collision = ops::enroll_voiceprint(&s, &mock, &original.id, &pcm).unwrap();
    drop(s);

    let s = Store::open(&root, false).unwrap();
    let db = Connection::open(&s.db_path).unwrap();
    assert_eq!(
        ops::voiceprint_profile_pcm(&s, &original.id)
            .unwrap()
            .as_ref(),
        Some(&pcm)
    );
    db.execute_batch(
        "CREATE TRIGGER fail_forget BEFORE DELETE ON voiceprint_samples
        BEGIN SELECT RAISE(ABORT, 'fail'); END;",
    )
    .unwrap();
    assert!(ops::forget_voiceprint(&s, &original.id).is_err());
    assert_eq!(ops::list_voiceprint_profiles(&s).unwrap().len(), 2);
    assert_eq!(
        ops::voiceprint_profile_pcm(&s, &original.id)
            .unwrap()
            .as_ref(),
        Some(&pcm)
    );
    db.execute_batch("DROP TRIGGER fail_forget").unwrap();
    assert!(ops::forget_voiceprint(&s, &original.id).unwrap());
    assert!(!ops::forget_voiceprint(&s, &original.id).unwrap());
    assert!(ops::voiceprint_profile_pcm(&s, &original.id)
        .unwrap()
        .is_none());
    assert_eq!(
        ops::voiceprint_profile_pcm(&s, &collision.id).unwrap(),
        Some(pcm)
    );
    let active: i64 = db
        .query_row("SELECT count(*) FROM voiceprint_samples", [], |r| r.get(0))
        .unwrap();
    assert_eq!(active, 1);
    assert_eq!(ops::list_voiceprint_profiles(&s).unwrap(), [collision]);

    db.execute_batch("DELETE FROM voiceprint_samples;").unwrap();
    let no_sample = ops::list_voiceprint_profiles(&s).unwrap().pop().unwrap();
    assert!(!no_sample.has_sample);
    assert!(ops::voiceprint_profile_pcm(&s, &no_sample.id)
        .unwrap()
        .is_none());
}

#[test]
fn portable_backup_restores_wav_and_fails_closed_on_loss() {
    let root=temp_dir("portable");
    let _cleanup=Cleanup(root.clone());
    let store=Store::open(&root.join("src"),false).unwrap();
    let now=Utc::now();
    let pcm=vec![1;32000];
    let digest=audio::recording_digest(&store::to_iso(now),&pcm);
    let path=store.audio_dir.join("demo.wav");
    audio::write_wav_synced(&path,&pcm).unwrap();
    store.commit_recording("phone","unique",&digest,"demo.wav",now,&pcm).unwrap();
    let dir=root.join("backups");
    let full=recovery::create_backup_with_audio(&store,&dir,true).unwrap();
    assert!(full.includes_audio);
    fs::write(&path, audio::encode_wav(&vec![0; pcm.len()])).unwrap();
    assert!(recovery::create_backup_with_audio(&store, &dir, true).is_err());
    fs::remove_file(path).unwrap();
    assert!(recovery::create_backup_with_audio(&store,&dir,true).is_err());
    assert_eq!(recovery::list_backups(&dir).unwrap().len(),1);
    let dst=root.join("restored");
    assert!(recovery::restore_snapshot(Path::new(&full.path),&dst).unwrap().includes_audio);
    assert_eq!(fs::read(dst.join("audio/demo.wav")).unwrap(),audio::encode_wav(&pcm));
    let broken=root.join("broken.sqlite3");
    fs::copy(&full.path,&broken).unwrap();
    Connection::open(&broken).unwrap().execute("DELETE FROM backup_wav",[]).unwrap();
    assert!(recovery::restore_snapshot(&broken,&root.join("invalid")).is_err());
}

#[test]
fn segment_sample_cannot_replace_an_existing_profile() {
    let root = temp_dir("segment-sample");
    let _cleanup = Cleanup(root.clone());
    let store = Store::open(&root, false).unwrap();
    let provider = MockVoiceprintProvider {
        loaded: std::sync::atomic::AtomicBool::new(false),
    };
    let pcm = [0, 12, 0, 13].repeat(8000);
    let original = ops::enroll_owner_voiceprint(&store, &provider, "Alice", &pcm, None, None, true).unwrap();
    let other = [0, 14, 0, 15].repeat(8000);
    let err = ops::enroll_owner_voiceprint(&store, &provider, "Alice", &other, None, None, true).unwrap_err();
    assert!(err.to_string().contains("conflict:"));
    let append = |target: &str, bytes: &[u8]| {
        ops::append_owner_clip(&store, &provider, "Alice", target, bytes)
    };
    assert!(append("another-profile", &other).is_err());
    assert!(append(&original.id, &pcm).is_err());
    assert!(append(&original.id, &other.repeat(16)).is_err());
    let updated = append(&original.id, &other).unwrap();
    assert_eq!(updated.samples.len(), 2);
    assert!(append(&original.id, &other).is_err());
    assert_eq!(ops::list_voiceprint_profiles(&store).unwrap()[0].samples.len(), 2);
    assert_eq!(ops::voiceprint_profile_pcm(&store, &original.id).unwrap(), Some(pcm));
}
