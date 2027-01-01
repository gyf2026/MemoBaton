//! Integration tests for P1 cross-device one-time pairing (`pairing.rs`)
//! and signed resource-pack lifecycle (`resources.rs` + `plugins.rs` + `semantic.rs`).

use chrono::{Duration, Utc};
use memobaton_core::pairing::{
    cancel_pairing_link, claim_pairing_link, create_pairing_link, force_pairing_expiry_for_test,
    list_pairing_links, preview_pairing_link, ClaimPairingRequest, CreatePairingRequest,
    PairingError, PairingPurpose,
};
use memobaton_core::plugins::PluginManager;
use memobaton_core::resources::{
    add_resource_ref, add_trusted_key, check_manifest, default_trial_load, delete_resource_version,
    directory_sha256, discover_local_models, generate_ed25519_keypair, install_resource_pack,
    list_resources, remove_resource_ref, resources_root, rollback_resource, sha256_hex,
    sign_manifest, CheckOptions, ResourceError, ResourceManifest, ResourceSource,
};
use memobaton_core::semantic::{ensure_semantic_schema, EmbeddingProvider, SemanticEngine};
use memobaton_core::store::Store;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "memophin-pair-res-{}-{}-{}",
        label,
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct CountingEmbeddingProvider {
    sig: String,
    bias: f32,
    loaded: std::sync::atomic::AtomicBool,
    unload_count: Arc<AtomicUsize>,
}

impl CountingEmbeddingProvider {
    fn new(sig: &str, bias: f32, unload_count: Arc<AtomicUsize>) -> Self {
        Self {
            sig: sig.to_string(),
            bias,
            loaded: std::sync::atomic::AtomicBool::new(true),
            unload_count,
        }
    }
}

impl EmbeddingProvider for CountingEmbeddingProvider {
    fn name(&self) -> &str {
        "test-local"
    }

    fn model_signature(&self) -> String {
        self.sig.clone()
    }

    fn is_available(&self) -> bool {
        true
    }

    fn is_loaded(&self) -> bool {
        self.loaded.load(Ordering::SeqCst)
    }

    fn unload(&self) {
        self.loaded.store(false, Ordering::SeqCst);
        self.unload_count.fetch_add(1, Ordering::SeqCst);
    }

    fn asset_bytes(&self) -> u64 {
        2048
    }

    fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        self.loaded.store(true, Ordering::SeqCst);
        Ok(texts
            .iter()
            .map(|t| {
                let len = (t.len().max(1)) as f32;
                vec![self.bias, len / 100.0, 0.25]
            })
            .collect())
    }
}

#[test]
fn management_requires_a_matching_live_claim_and_rechecks_stale_issuers() {
    use memobaton_core::pairing::create_mobile_management_link;
    let dir = temp_dir("paired-owner");
    let store = Store::open(&dir, false).unwrap();
    store.insert_token("root", "local", &["owner"], "console").unwrap();
    let owner = store.verify_token("local").unwrap().unwrap();
    let request = CreatePairingRequest {
        purpose: PairingPurpose::MobileClient,
        name: None,
        display_name: None,
        scopes: None,
        allowed_sources: None,
        ttl_secs: None,
        base_url: Some("https://example.test".into()),
    };
    assert!(create_pairing_link(&store, request.clone()).is_err());
    let link = create_mobile_management_link(&store, request.clone(), &owner).unwrap();
    assert!(preview_pairing_link(&store, &link.secret).unwrap().grants_owner);
    let claim = claim_pairing_link(&store, ClaimPairingRequest {
        secret: link.secret,
        expected_purpose: Some(PairingPurpose::MobileClient),
        expected_instance_id: Some(link.instance_id),
        device_name: None,
    }).unwrap();
    let live = || store.verify_token(&claim.token).unwrap().unwrap();
    let phone = live();
    assert!(phone.is_owner());
    let cannot_issue = || {
        assert!(!live().is_owner());
        assert!(matches!(
            create_mobile_management_link(&store, request.clone(), &phone),
            Err(PairingError::ForbiddenScope(_))
        ));
    };
    // Admin is now unified with owner; downgrading to non-owner scope revokes delegation.
    store.update_token(phone.id, Some(vec!["admin".into()]), None, None).unwrap();
    assert!(live().is_owner());
    store.update_token(phone.id, Some(vec!["memory:read".into()]), None, None).unwrap();
    cannot_issue();
    store.update_token(phone.id, Some(vec!["owner".into()]), None, None).unwrap();
    assert!(live().is_owner());
    store.revoke_token(&phone.name).unwrap();
    assert!(store.verify_token(&claim.token).unwrap().is_none());
    assert!(create_mobile_management_link(&store, request, &phone).is_err());
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pairing_empty_db_preview_non_consuming_and_no_secret_stored() {
    let dir = temp_dir("pair-empty");
    let store = Store::open(&dir, false).unwrap();

    // Works on a completely empty DB using recorder pairing (mobile_client requires owner).
    assert_eq!(store.counts().unwrap().tokens, 0);
    let created = create_pairing_link(
        &store,
        CreatePairingRequest {
            purpose: PairingPurpose::DeviceRecord,
            name: Some("pixel-9".into()),
            display_name: Some("My Pixel".into()),
            scopes: None,
            allowed_sources: None,
            ttl_secs: None,
            base_url: Some("https://memophin.example/app".into()),
        },
    )
    .unwrap();
    assert!(created.url.starts_with("https://memophin.example/app#pair="));
    assert_eq!(created.ttl_secs, 600);
    assert_eq!(created.scopes, vec!["transcript:write"]);

    // Plaintext secret is never stored in DB or returned by listing.
    let raw_secret_in_db: i64 = store
        .with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM pairing_links WHERE secret_hash = ?1 OR id = ?1",
                rusqlite::params![created.secret],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(raw_secret_in_db, 0);

    let listed = list_pairing_links(&store, 10).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].status, "active");
    let listed_json = serde_json::to_string(&listed).unwrap();
    assert!(!listed_json.contains(&created.secret));
    assert!(!listed_json.contains("secret_hash"));

    // Preview multiple times does NOT consume the link.
    for _ in 0..3 {
        let prev = preview_pairing_link(&store, &created.secret).unwrap();
        assert!(prev.valid);
        assert_eq!(prev.instance_id.as_deref(), Some(created.instance_id.as_str()));
        assert_eq!(prev.purpose.as_deref(), Some("device_record"));
        assert_eq!(prev.display_name.as_deref(), Some("My Pixel"));
    }

    // Wrong purpose rejected WITHOUT consuming link or minting orphan tokens.
    let err = claim_pairing_link(
        &store,
        ClaimPairingRequest {
            secret: created.secret.clone(),
            expected_purpose: Some(PairingPurpose::DesktopRecorder),
            expected_instance_id: None,
            device_name: None,
        },
    )
    .unwrap_err();
    assert!(matches!(err, PairingError::PurposeMismatch { .. }));
    assert_eq!(store.counts().unwrap().tokens, 0);

    // Wrong instance_id rejected WITHOUT consuming link or minting orphan tokens.
    let err2 = claim_pairing_link(
        &store,
        ClaimPairingRequest {
            secret: created.secret.clone(),
            expected_purpose: Some(PairingPurpose::DeviceRecord),
            expected_instance_id: Some("wrong-instance-id".into()),
            device_name: None,
        },
    )
    .unwrap_err();
    assert_eq!(err2, PairingError::InstanceMismatch);
    assert_eq!(store.counts().unwrap().tokens, 0);

    // Real claim succeeds once and mints a revocable token.
    let claimed = claim_pairing_link(
        &store,
        ClaimPairingRequest {
            secret: created.secret.clone(),
            expected_purpose: Some(PairingPurpose::DeviceRecord),
            expected_instance_id: Some(created.instance_id.clone()),
            device_name: Some("pixel-9".into()),
        },
    )
    .unwrap();
    assert!(claimed.ok);
    assert!(claimed.token.starts_with("lk_"));
    let principal = store.verify_token(&claimed.token).unwrap().unwrap();
    assert!(!principal.can_admin());
    assert!(principal.has_scope("transcript:write"));
    assert!(!principal.has_scope("memory:read"));

    // Replay is rejected with AlreadyClaimed and no extra token is created.
    let replay = claim_pairing_link(
        &store,
        ClaimPairingRequest {
            secret: created.secret.clone(),
            expected_purpose: None,
            expected_instance_id: None,
            device_name: None,
        },
    )
    .unwrap_err();
    assert_eq!(replay, PairingError::AlreadyClaimed);
    assert_eq!(store.counts().unwrap().tokens, 1);

    // Owner's link name/display_name takes precedence over client-supplied "Android" label.
    let owner_tok = "tok_owner_pair_name";
    store.insert_token("owner-pair-name", owner_tok, &["owner"], "console").unwrap();
    let owner = store.verify_token(owner_tok).unwrap().unwrap();
    let mgmt_link = memobaton_core::pairing::create_mobile_management_link(
        &store,
        CreatePairingRequest {
            purpose: PairingPurpose::MobileClient,
            name: Some("my-client".into()),
            display_name: Some("小米 17 Ultra".into()),
            scopes: None,
            allowed_sources: None,
            ttl_secs: Some(600),
            base_url: Some("https://hub.example".into()),
        },
        &owner,
    )
    .unwrap();
    let mgmt_claim = claim_pairing_link(
        &store,
        ClaimPairingRequest {
            secret: mgmt_link.secret,
            expected_purpose: Some(PairingPurpose::MobileClient),
            expected_instance_id: Some(mgmt_link.instance_id),
            device_name: Some("Android".into()),
        },
    )
    .unwrap();
    assert_eq!(mgmt_claim.token_name, "my-client");
    assert_eq!(mgmt_claim.display_name, "小米 17 Ultra");

    // Preview after claim reports valid=false (claimed).
    let prev_after = preview_pairing_link(&store, &created.secret).unwrap();
    assert!(!prev_after.valid);
    assert_eq!(prev_after.reason.as_deref(), Some("claimed"));

    // Revoking minted token invalidates it immediately.
    assert!(store.revoke_token(&claimed.token_name).unwrap());
    assert!(store.verify_token(&claimed.token).unwrap().is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pairing_privilege_guards_cancel_expiry_and_concurrent_race() {
    let dir = temp_dir("pair-guards");
    let store = Arc::new(Store::open(&dir, false).unwrap());

    // Caller-supplied raw scopes cannot issue an owner or admin pairing.
    for purpose in [
        PairingPurpose::DeviceRecord,
        PairingPurpose::DesktopRecorder,
        PairingPurpose::MobileClient,
        PairingPurpose::RemoteSync,
    ] {
        let e_owner = create_pairing_link(
            &store,
            CreatePairingRequest {
                purpose,
                name: None,
                display_name: None,
                scopes: Some(vec!["owner".into()]),
                allowed_sources: None,
                ttl_secs: Some(60),
                base_url: None,
            },
        )
        .unwrap_err();
        assert!(matches!(e_owner, PairingError::ForbiddenScope(_)));

        let e_admin = create_pairing_link(
            &store,
            CreatePairingRequest {
                purpose,
                name: None,
                display_name: None,
                scopes: Some(vec!["admin".into()]),
                allowed_sources: None,
                ttl_secs: Some(60),
                base_url: None,
            },
        )
        .unwrap_err();
        assert!(matches!(e_admin, PairingError::ForbiddenScope(_)));
    }

    // Recording purpose cannot include memory:read.
    let e_rec = create_pairing_link(
        &store,
        CreatePairingRequest {
            purpose: PairingPurpose::DeviceRecord,
            name: None,
            display_name: None,
            scopes: Some(vec!["transcript:write".into(), "memory:read".into()]),
            allowed_sources: None,
            ttl_secs: Some(60),
            base_url: None,
        },
    )
    .unwrap_err();
    assert!(matches!(e_rec, PairingError::ForbiddenScope(_)));

    // TTL > 3600 rejected.
    let e_ttl = create_pairing_link(
        &store,
        CreatePairingRequest {
            purpose: PairingPurpose::DeviceRecord,
            name: None,
            display_name: None,
            scopes: None,
            allowed_sources: None,
            ttl_secs: Some(3601),
            base_url: None,
        },
    )
    .unwrap_err();
    assert!(matches!(e_ttl, PairingError::InvalidInput(_)));

    // Cancelled link rejected on preview & claim.
    let to_cancel = create_pairing_link(
        &store,
        CreatePairingRequest {
            purpose: PairingPurpose::DesktopRecorder,
            name: Some("laptop".into()),
            display_name: None,
            scopes: None,
            allowed_sources: None,
            ttl_secs: Some(300),
            base_url: None,
        },
    )
    .unwrap();
    assert!(cancel_pairing_link(&store, &to_cancel.id).unwrap());
    assert!(!preview_pairing_link(&store, &to_cancel.secret).unwrap().valid);
    assert_eq!(
        claim_pairing_link(
            &store,
            ClaimPairingRequest {
                secret: to_cancel.secret,
                expected_purpose: None,
                expected_instance_id: None,
                device_name: None,
            }
        )
        .unwrap_err(),
        PairingError::Cancelled
    );

    // Expired link rejected on preview & claim.
    let to_expire = create_pairing_link(
        &store,
        CreatePairingRequest {
            purpose: PairingPurpose::DeviceRecord,
            name: None,
            display_name: None,
            scopes: None,
            allowed_sources: None,
            ttl_secs: Some(60),
            base_url: None,
        },
    )
    .unwrap();
    force_pairing_expiry_for_test(&store, &to_expire.id, Utc::now() - Duration::seconds(5))
        .unwrap();
    assert_eq!(
        preview_pairing_link(&store, &to_expire.secret)
            .unwrap()
            .reason
            .as_deref(),
        Some("expired")
    );
    assert_eq!(
        claim_pairing_link(
            &store,
            ClaimPairingRequest {
                secret: to_expire.secret,
                expected_purpose: None,
                expected_instance_id: None,
                device_name: None,
            }
        )
        .unwrap_err(),
        PairingError::Expired
    );

    // Prepare independent connections before spawning any waiters. If setup fails,
    // the test must report the error instead of stranding peers at the barrier.
    let race = create_pairing_link(
        &store,
        CreatePairingRequest {
            purpose: PairingPurpose::DeviceRecord,
            name: Some("race-dev".into()),
            display_name: None,
            scopes: None,
            allowed_sources: None,
            ttl_secs: Some(300),
            base_url: None,
        },
    )
    .unwrap();
    let connections: Vec<_> = (0..8).map(|_| Store::open(&dir, false).unwrap()).collect();
    let barrier = Arc::new(Barrier::new(connections.len()));
    let mut handles = Vec::new();
    for (i, s) in connections.into_iter().enumerate() {
        let secret = race.secret.clone();
        let bar = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            bar.wait();
            claim_pairing_link(
                &s,
                ClaimPairingRequest {
                    secret,
                    expected_purpose: Some(PairingPurpose::DeviceRecord),
                    expected_instance_id: None,
                    device_name: Some(format!("racer-{i}")),
                },
            )
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let ok_count = results.iter().filter(|r| r.is_ok()).count();
    let already_claimed = results
        .iter()
        .filter(|r| matches!(r, Err(PairingError::AlreadyClaimed)))
        .count();
    assert_eq!(ok_count, 1, "strictly one concurrent claim must succeed");
    assert_eq!(already_claimed, 7);
    assert_eq!(store.counts().unwrap().tokens, 1, "zero orphan tokens");

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resources_ed25519_verification_staging_trial_load_rollback_and_refcheck() {
    let dir = temp_dir("resources-life");
    let store = Store::open(&dir, false).unwrap();
    let (pkcs8, pub_hex) = generate_ed25519_keypair().unwrap();
    add_trusted_key(&store, "release-k1", &pub_hex, "Test Release Key").unwrap();

    // Seed user data that MUST survive resource delete/rollback/failure.
    store
        .insert_memory("user-src", "agent", "summary", "keep this memory", None, Utc::now())
        .unwrap();

    let v1_bytes = br#"{"model":"bge-small","version":"1.0.0","dims":3}"#.to_vec();
    let mut m1 = ResourceManifest {
        id: "semantic-bge-small".into(),
        version: "1.0.0".into(),
        kind: "semantic".into(),
        engine: "semantic-local".into(),
        platform: "any".into(),
        arch: "any".into(),
        sha256: sha256_hex(&v1_bytes),
        size_bytes: v1_bytes.len() as u64,
        min_free_bytes: None,
        key_id: "release-k1".into(),
        signature: String::new(),
        model_signature: "local:bge-small@1.0.0".into(),
        entry_file: "model.json".into(),
    };
    m1.signature = sign_manifest(&m1, &pkcs8).unwrap();

    // Reject missing signature.
    let mut no_sig = m1.clone();
    no_sig.signature.clear();
    let chk_missing = check_manifest(&store, &no_sig, &CheckOptions::strict());
    assert!(!chk_missing.accepted);
    assert!(chk_missing.reasons.iter().any(|r| r.code == "missing_signature"));

    // Reject tampered manifest (bad Ed25519 signature).
    let mut tampered = m1.clone();
    tampered.size_bytes += 1;
    let chk_bad = check_manifest(&store, &tampered, &CheckOptions::strict());
    assert!(!chk_bad.accepted);
    assert!(!chk_bad.signature_verified);
    assert!(chk_bad.reasons.iter().any(|r| r.code == "invalid_signature"));

    // Reject untrusted key_id.
    let (_, other_pub) = generate_ed25519_keypair().unwrap();
    let _ = other_pub;
    let mut untrusted = m1.clone();
    untrusted.key_id = "unknown-k9".into();
    let chk_untrusted = check_manifest(&store, &untrusted, &CheckOptions::strict());
    assert!(!chk_untrusted.accepted);
    assert!(chk_untrusted.reasons.iter().any(|r| r.code == "untrusted_key"));

    // Reject wrong platform, wrong engine, insufficient disk space, and path traversal.
    let mut wrong_plat = m1.clone();
    wrong_plat.platform = "solaris".into();
    let chk_plat = check_manifest(&store, &wrong_plat, &CheckOptions::strict());
    assert!(chk_plat.reasons.iter().any(|r| r.code == "platform_mismatch"));

    let mut wrong_engine = m1.clone();
    wrong_engine.engine = "nonexistent-engine".into();
    let chk_eng = check_manifest(&store, &wrong_engine, &CheckOptions::strict());
    assert!(chk_eng.reasons.iter().any(|r| r.code == "engine_incompatible"));

    let chk_space = check_manifest(
        &store,
        &m1,
        &CheckOptions {
            available_bytes: Some(10),
            supported_engines: Some(vec!["semantic-local".into()]),
            require_signature: true,
            actual_sha256: Some(sha256_hex(&v1_bytes)),
        },
    );
    assert!(chk_space.reasons.iter().any(|r| r.code == "insufficient_space"));

    let mut traversal = m1.clone();
    traversal.entry_file = "../escape.bin".into();
    let chk_trav = check_manifest(&store, &traversal, &CheckOptions::strict());
    assert!(chk_trav.reasons.iter().any(|r| r.code == "path_traversal"));

    // Install v1.0.0 cleanly.
    let opts = CheckOptions::strict();
    let res1 = install_resource_pack(
        &store,
        &m1,
        ResourceSource::SingleFile(&v1_bytes),
        &opts,
        default_trial_load,
    )
    .unwrap();
    assert!(res1.ok);
    assert!(res1.signature_verified);
    assert_eq!(res1.active_version.as_deref(), Some("1.0.0"));
    assert_eq!(res1.previous_version, None);

    // Failed install (corrupt payload SHA mismatch) leaves v1.0.0 untouched & cleans staging.
    let v2_bytes = br#"{"model":"bge-small","version":"2.0.0","dims":3}"#.to_vec();
    let mut m2 = ResourceManifest {
        id: "semantic-bge-small".into(),
        version: "2.0.0".into(),
        kind: "semantic".into(),
        engine: "semantic-local".into(),
        platform: "any".into(),
        arch: "any".into(),
        sha256: sha256_hex(&v2_bytes),
        size_bytes: v2_bytes.len() as u64,
        min_free_bytes: None,
        key_id: "release-k1".into(),
        signature: String::new(),
        model_signature: "local:bge-small@2.0.0".into(),
        entry_file: "model.json".into(),
    };
    m2.signature = sign_manifest(&m2, &pkcs8).unwrap();

    let corrupt_err = install_resource_pack(
        &store,
        &m2,
        ResourceSource::SingleFile(b"corrupted-bytes"),
        &opts,
        default_trial_load,
    )
    .unwrap_err();
    assert!(matches!(corrupt_err, ResourceError::Rejected(_)));
    let rep_after_corrupt = list_resources(&store).unwrap();
    assert_eq!(
        rep_after_corrupt.pointers[0].active_version.as_deref(),
        Some("1.0.0")
    );

    // Failed trial load discards staging and retains v1.0.0 untouched!
    let trial_err = install_resource_pack(
        &store,
        &m2,
        ResourceSource::SingleFile(&v2_bytes),
        &opts,
        |_dir, _m| Err("incompatible tensor header".into()),
    )
    .unwrap_err();
    assert!(matches!(trial_err, ResourceError::TrialLoadFailed { .. }));
    assert!(
        !resources_root(&store)
            .join("staging")
            .join("semantic-bge-small")
            .join("2.0.0")
            .exists(),
        "staging dir must be cleaned up on trial load failure"
    );
    let rep_after_trial = list_resources(&store).unwrap();
    assert_eq!(
        rep_after_trial.pointers[0].active_version.as_deref(),
        Some("1.0.0")
    );

    // Seed vectors under v1 model_signature, then install v2 -> old vectors must be cleared!
    store
        .with_conn(|conn| {
            ensure_semantic_schema(conn)?;
            conn.execute(
                "INSERT INTO semantic_vectors(kind, ref_id, scope, source, model_signature, dims, content_hash, vector_blob, updated_at)
                 VALUES ('memory', '1', 'p:demo', 'user-src', 'local:bge-small@1.0.0', 3, 'h1', X'0000803f0000000000000000', '2026-01-01T00:00:00Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let res2 = install_resource_pack(
        &store,
        &m2,
        ResourceSource::SingleFile(&v2_bytes),
        &opts,
        default_trial_load,
    )
    .unwrap();
    assert_eq!(res2.active_version.as_deref(), Some("2.0.0"));
    assert_eq!(res2.previous_version.as_deref(), Some("1.0.0"));
    assert_eq!(res2.cleared_stale_vectors, 1);

    // Delete active version refused.
    assert!(matches!(
        delete_resource_version(&store, "semantic-bge-small", "2.0.0"),
        Err(ResourceError::InUse(_))
    ));

    // Add reference to v1.0.0 -> deleting v1.0.0 refused while referenced!
    add_resource_ref(&store, "semantic-bge-small", "1.0.0", "plugin.semantic").unwrap();
    assert!(matches!(
        delete_resource_version(&store, "semantic-bge-small", "1.0.0"),
        Err(ResourceError::InUse(_))
    ));

    // Rollback switches back to 1.0.0 cleanly (previous becomes 2.0.0).
    let rb = rollback_resource(&store, "semantic-bge-small").unwrap();
    assert_eq!(rb.active_version, "1.0.0");
    assert_eq!(rb.previous_version.as_deref(), Some("2.0.0"));

    // Deleting now-inactive, unreferenced 2.0.0 succeeds and preserves user memories!
    let del = delete_resource_version(&store, "semantic-bge-small", "2.0.0").unwrap();
    assert!(del.ok);
    assert!(del.preserves.contains(&"memories".to_string()));
    assert_eq!(store.counts().unwrap().memories, 1);
    remove_resource_ref(&store, "semantic-bge-small", "1.0.0", "plugin.semantic").unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resources_discover_local_sherpa_model_and_reuse_without_redownload() {
    let dir = temp_dir("resources-discover");
    let asr_dir = dir.join("models").join("asr").join("sensevoice-small-int8");
    std::fs::create_dir_all(&asr_dir).unwrap();
    std::fs::write(asr_dir.join("model.int8.onnx"), b"fake-onnx-weights").unwrap();
    std::fs::write(asr_dir.join("tokens.txt"), b"hello 0\n").unwrap();

    let store = Store::open(&dir, false).unwrap();
    let found = discover_local_models(&store);
    assert!(found.iter().any(|m| m.kind == "asr" && m.reusable && m.engine == "sherpa-onnx"));

    // Multi-file directory SHA256 works cleanly.
    let (digest, size) = directory_sha256(&asr_dir).unwrap();
    assert_eq!(digest.len(), 64);
    assert!(size > 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn semantic_vector_model_switch_never_mixes_and_disable_releases_provider() {
    let dir = temp_dir("sem-switch");
    let store = Arc::new(Store::open(&dir, false).unwrap());
    store
        .insert_memory("s1", "agent", "summary", "alpha memory document", None, Utc::now())
        .unwrap();

    let unloads = Arc::new(AtomicUsize::new(0));
    let sem = Arc::new(SemanticEngine::with_provider(
        Arc::new(CountingEmbeddingProvider::new("model-v1", 1.0, Arc::clone(&unloads))),
        true,
        -1.0,
    ));

    let b1 = sem.index_pending(&store, 10).unwrap();
    assert_eq!(b1.indexed, 1);
    assert_eq!(b1.model_signature, "model-v1");

    // Switch provider to model-v2: search must NEVER return v1 vectors!
    sem.set_provider(Some(Arc::new(CountingEmbeddingProvider::new(
        "model-v2",
        0.5,
        Arc::clone(&unloads),
    ))));
    let hits_before = sem
        .search_vectors(&store, "alpha", None, None, None, 10)
        .unwrap()
        .unwrap();
    assert!(hits_before.is_empty(), "old model-v1 vectors must never mix into model-v2 search");

    // Re-indexing cleans model-v1 vectors and builds model-v2 vectors.
    let b2 = sem.index_pending(&store, 10).unwrap();
    assert_eq!(b2.cleaned_old_model, 1);
    assert_eq!(b2.indexed, 1);
    let hits_after = sem
        .search_vectors(&store, "alpha", None, None, None, 10)
        .unwrap()
        .unwrap();
    assert_eq!(hits_after.len(), 1);

    // Disabling semantic plugin releases dedicated provider handle via `unload()`.
    let mgr = PluginManager::new_with_providers(
        Arc::clone(&store),
        "0.1.0",
        false,
        Arc::new(memobaton_core::sherpa::SherpaFfiAsrProvider::new(None, Some(dir.clone()))),
        Arc::clone(&sem),
        Arc::new(memobaton_core::ops::UninstalledVoiceprintProvider),
    );
    let before_unload = unloads.load(Ordering::SeqCst);
    let disabled = mgr.disable("semantic").unwrap();
    assert_eq!(disabled.plugin.effective_state, "disabled");
    assert!(unloads.load(Ordering::SeqCst) > before_unload);

    // Enabling semantic offline with no local resource pack or configured provider reports missing_model
    // (never downloads, never falls back to cloud).
    sem.set_provider(None);
    let enabled = mgr.enable("semantic").unwrap();
    assert_eq!(enabled.plugin.effective_state, "missing_model");
    assert!(enabled
        .plugin
        .last_error
        .as_deref()
        .is_some_and(|e| e.contains("missing_model")));

    // Update check without manifest remains honestly `check_implemented: false`.
    let upd_plain = mgr.update("semantic", true, None).unwrap();
    assert_eq!(upd_plain.check_implemented, Some(false));

    // Update check WITH a signed manifest returns `check_implemented: true`!
    let (pkcs8, pub_hex) = generate_ed25519_keypair().unwrap();
    add_trusted_key(&store, "k-upd", &pub_hex, "Update Key").unwrap();
    let payload = b"{\"dims\":3}";
    let mut manifest = ResourceManifest {
        id: "sem-pack".into(),
        version: "1.0.0".into(),
        kind: "semantic".into(),
        engine: "semantic-local".into(),
        platform: "any".into(),
        arch: "any".into(),
        sha256: sha256_hex(payload),
        size_bytes: payload.len() as u64,
        min_free_bytes: None,
        key_id: "k-upd".into(),
        signature: String::new(),
        model_signature: "local:sem-pack@1.0.0".into(),
        entry_file: "model.json".into(),
    };
    manifest.signature = sign_manifest(&manifest, &pkcs8).unwrap();
    let upd_manifest = mgr
        .update_with_manifest("semantic", true, None, Some(&manifest))
        .unwrap();
    assert_eq!(upd_manifest.check_implemented, Some(true));
    assert_eq!(upd_manifest.available, Some(true));
    assert!(upd_manifest.ok);

    mgr.stop_all_workers();
    let _ = std::fs::remove_dir_all(&dir);
}
