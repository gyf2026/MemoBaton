//! Track A compatibility, security, and guided-use core tests.

use memobaton_core::asr::CloudAsrConfig;
use memobaton_core::guided::{
    build_model_catalog, dismiss_watchlist_item, list_watchlist, load_guided_settings,
    save_guided_settings, GuidedSettings,
};
use memobaton_core::network::{advertised_hostnames, save_advertised_urls, set_tailscale_funnel};
use memobaton_core::ops::VoiceprintProvider;
use memobaton_core::plugins::PluginManager;
use memobaton_core::recovery::{create_backup, restore_snapshot};
use memobaton_core::resources::{
    add_trusted_key, check_manifest, default_trial_load, download_and_install_resource_pack,
    generate_ed25519_keypair, install_resource_pack, resources_root, sha256_hex, sign_manifest,
    validate_archive_entry_path, validate_tar_header_bytes, validate_zip_archive_bytes,
    CheckOptions, DownloadOptions, ResourceManifest, ResourceSource,
};
use memobaton_core::semantic::{ensure_semantic_schema, EmbeddingConfig};
use memobaton_core::sherpa::discover_asr_model;
use memobaton_core::store::{mint_token, Store, StoreError, KV_REQUIRE_TOKEN};
use memobaton_core::voiceprint_ffi::SherpaFfiVoiceprintProvider;
use memobaton_core::{env_var_compat, DB_FILENAME, LEGACY_DB_FILENAME};
use std::path::PathBuf;
use std::sync::Arc;

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "memobaton-track-a-{label}-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn sqlite_opens_legacy_memophin_db_in_place_without_empty_shadow_db() {
    let dir = temp_dir("legacy-db");
    // Seed a legacy `memophin.sqlite3` database first.
    let legacy_path = dir.join(LEGACY_DB_FILENAME);
    let temp_seed = temp_dir("legacy-seed");
    let seed = Store::open(&temp_seed, false).unwrap();
    seed.insert_memory("src-a", "agent", "summary", "precious legacy memory", None, chrono::Utc::now())
        .unwrap();
    drop(seed);
    std::fs::copy(temp_seed.join(DB_FILENAME), &legacy_path).unwrap();
    let _ = std::fs::remove_dir_all(&temp_seed);

    // Reopen `dir`: must select `memophin.sqlite3` in-place and NOT create `memobaton.sqlite3`.
    let reopened = Store::open(&dir, false).unwrap();
    assert_eq!(reopened.db_path, legacy_path);
    assert!(!dir.join(DB_FILENAME).exists());
    assert_eq!(reopened.counts().unwrap().memories, 1);

    // Fresh directory defaults to `memobaton.sqlite3`.
    let fresh_dir = temp_dir("fresh-db");
    let fresh = Store::open(&fresh_dir, false).unwrap();
    assert_eq!(fresh.db_path, fresh_dir.join(DB_FILENAME));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&fresh_dir);
}

#[test]
fn backup_uses_memobaton_prefix_and_restore_accepts_legacy_prefix() {
    let dir = temp_dir("backup-compat");
    let backup_dir = temp_dir("backup-out");
    let store = Store::open(&dir, false).unwrap();
    store
        .insert_memory("s1", "agent", "summary", "backup me", None, chrono::Utc::now())
        .unwrap();
    let manifest = create_backup(&store, &backup_dir).unwrap();
    assert!(manifest.filename.starts_with("memobaton-backup-"));

    // Restore new backup name.
    let restore_new = temp_dir("restore-new");
    let _ = std::fs::remove_dir_all(&restore_new);
    let rep1 = restore_snapshot(&PathBuf::from(&manifest.path), &restore_new).unwrap();
    assert_eq!(rep1.counts.memories, 1);
    assert!(PathBuf::from(&rep1.db_path).ends_with(DB_FILENAME));

    // Rename copy to legacy `memophin-backup-*.sqlite3` and verify restore accepts it.
    let legacy_backup = backup_dir.join("memophin-backup-legacy123.sqlite3");
    std::fs::copy(&manifest.path, &legacy_backup).unwrap();
    let restore_old = temp_dir("restore-old");
    let _ = std::fs::remove_dir_all(&restore_old);
    let rep2 = restore_snapshot(&legacy_backup, &restore_old).unwrap();
    assert_eq!(rep2.counts.memories, 1);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&backup_dir);
    let _ = std::fs::remove_dir_all(&restore_new);
    let _ = std::fs::remove_dir_all(&restore_old);
}

#[test]
fn env_compat_prefers_memobaton_and_falls_back_to_memophin() {
    let k_new = "MEMOBATON_TEST_COMPAT_KEY";
    let k_old = "MEMOPHIN_TEST_COMPAT_KEY";
    std::env::remove_var(k_new);
    std::env::remove_var(k_old);
    assert_eq!(env_var_compat(k_new, k_old), None);

    std::env::set_var(k_old, "legacy-val");
    assert_eq!(env_var_compat(k_new, k_old).as_deref(), Some("legacy-val"));

    std::env::set_var(k_new, "primary-val");
    assert_eq!(env_var_compat(k_new, k_old).as_deref(), Some("primary-val"));

    std::env::remove_var(k_new);
    std::env::remove_var(k_old);
}

#[test]
fn resource_signature_accepts_new_and_legacy_domains() {
    let dir = temp_dir("res-sig-compat");
    let store = Store::open(&dir, false).unwrap();
    let (pkcs8, pub_hex) = generate_ed25519_keypair().unwrap();
    add_trusted_key(&store, "k1", &pub_hex, "Test Key").unwrap();

    let payload = b"{\"dims\":3}";
    let mut manifest = ResourceManifest {
        id: "sem-compat".into(),
        version: "1.0.0".into(),
        kind: "semantic".into(),
        engine: "semantic-local".into(),
        platform: "any".into(),
        arch: "any".into(),
        sha256: sha256_hex(payload),
        size_bytes: payload.len() as u64,
        min_free_bytes: Some(1024),
        key_id: "k1".into(),
        signature: String::new(),
        model_signature: "test:compat:1".into(),
        entry_file: "model.json".into(),
    };
    manifest.signature = sign_manifest(&manifest, &pkcs8).unwrap();
    let r_new = check_manifest(&store, &manifest, &CheckOptions::strict());
    assert!(r_new.accepted && r_new.signature_verified);

    // Sign with legacy `memophin-resource-v1\n` domain and verify fallback acceptance.
    let kp = ring::signature::Ed25519KeyPair::from_pkcs8(&pkcs8).unwrap();
    let legacy_sig = kp.sign(&manifest.legacy_canonical_signing_bytes());
    manifest.signature = hex::encode(legacy_sig.as_ref());
    let r_old = check_manifest(&store, &manifest, &CheckOptions::strict());
    assert!(r_old.accepted && r_old.signature_verified);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn completed_part_file_skips_range_416_and_installs_via_sha256() {
    let dir = temp_dir("part-skip-416");
    let store = Store::open(&dir, false).unwrap();
    let (pkcs8, pub_hex) = generate_ed25519_keypair().unwrap();
    add_trusted_key(&store, "k-part", &pub_hex, "Part Key").unwrap();

    let payload = b"{\"dims\":4}";
    let mut manifest = ResourceManifest {
        id: "sem-part".into(),
        version: "1.0.0".into(),
        kind: "semantic".into(),
        engine: "semantic-local".into(),
        platform: "any".into(),
        arch: "any".into(),
        sha256: sha256_hex(payload),
        size_bytes: payload.len() as u64,
        min_free_bytes: Some(1024),
        key_id: "k-part".into(),
        signature: String::new(),
        model_signature: "test:part:1".into(),
        entry_file: "model.json".into(),
    };
    manifest.signature = sign_manifest(&manifest, &pkcs8).unwrap();

    // Pre-populate completed `.part` file.
    let part_dir = resources_root(&store).join("staging").join("downloads");
    std::fs::create_dir_all(&part_dir).unwrap();
    std::fs::write(part_dir.join("sem-part-1.0.0.part"), payload).unwrap();

    // Point to an unreachable loopback port; must succeed WITHOUT touching network.
    let opts = DownloadOptions {
        allow_loopback: true,
        max_bytes: 1024 * 1024,
        timeout_secs: 2,
        check_opts: CheckOptions::strict(),
    };
    let out = download_and_install_resource_pack(
        &store,
        &manifest,
        "http://127.0.0.1:9/model.json",
        &opts,
        default_trial_load,
    )
    .await
    .unwrap();
    assert!(out.ok);
    assert_eq!(out.downloaded_bytes, 0);
    assert_eq!(out.resumed_from_bytes, payload.len() as u64);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn archive_validation_blocks_zip_slip_symlinks_and_hardlinks() {
    assert!(validate_archive_entry_path("../evil.txt").is_err());
    assert!(validate_archive_entry_path("/etc/passwd").is_err());
    assert!(validate_archive_entry_path("dir\\evil.txt").is_err());
    assert!(validate_archive_entry_path("C:/windows/system32").is_err());
    assert!(validate_archive_entry_path("safe/model.onnx").is_ok());

    // Craft minimal ZIP with central directory entry `../escape.onnx`.
    let make_zip = |name: &[u8], unix_mode: u32| -> Vec<u8> {
        let mut buf = Vec::new();
        let cd_offset = buf.len() as u32;
        buf.extend_from_slice(b"PK\x01\x02");
        buf.extend_from_slice(&((3u16 << 8) | 20).to_le_bytes()); // version made by (Unix)
        buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
        buf.extend_from_slice(&[0u8; 20]); // flags, method, time, date, crc, sizes
        buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        buf.extend_from_slice(&0u16.to_le_bytes()); // comment len
        buf.extend_from_slice(&0u16.to_le_bytes()); // disk
        buf.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        buf.extend_from_slice(&(unix_mode << 16).to_le_bytes()); // external attr
        buf.extend_from_slice(&0u32.to_le_bytes()); // local hdr offset
        buf.extend_from_slice(name);
        let cd_size = (buf.len() as u32) - cd_offset;
        buf.extend_from_slice(b"PK\x05\x06");
        buf.extend_from_slice(&[0u8; 4]);
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&cd_size.to_le_bytes());
        buf.extend_from_slice(&cd_offset.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf
    };

    assert!(validate_zip_archive_bytes(&make_zip(b"../escape.onnx", 0o100644)).is_err());
    assert!(validate_zip_archive_bytes(&make_zip(b"link.onnx", 0o120777)).is_err());
    assert!(validate_zip_archive_bytes(&make_zip(b"ok/model.onnx", 0o100644)).is_ok());

    // Craft minimal POSIX TAR header for symlink (`2`), hardlink (`1`), traversal.
    let make_tar = |name: &[u8], typeflag: u8| -> Vec<u8> {
        let mut hdr = vec![0u8; 512];
        hdr[..name.len()].copy_from_slice(name);
        hdr[156] = typeflag;
        hdr
    };
    assert!(validate_tar_header_bytes(&make_tar(b"evil", b'2')).is_err());
    assert!(validate_tar_header_bytes(&make_tar(b"hard", b'1')).is_err());
    assert!(validate_tar_header_bytes(&make_tar(b"../slip", b'0')).is_err());
    assert!(validate_tar_header_bytes(&make_tar(b"ok/tokens.txt", b'0')).is_ok());
}

#[test]
fn asr_trial_load_rejects_missing_tokens_or_onnx() {
    let dir = temp_dir("asr-trial");
    std::fs::write(dir.join("model.int8.onnx"), b"dummy-onnx").unwrap();
    let manifest = ResourceManifest {
        id: "asr-test".into(),
        version: "1.0.0".into(),
        kind: "asr".into(),
        engine: "sherpa-onnx".into(),
        platform: "any".into(),
        arch: "any".into(),
        sha256: "a".repeat(64),
        size_bytes: 10,
        min_free_bytes: None,
        key_id: String::new(),
        signature: String::new(),
        model_signature: String::new(),
        entry_file: "model.int8.onnx".into(),
    };
    let err = default_trial_load(&dir, &manifest).unwrap_err();
    assert!(err.contains("tokens.txt"), "unexpected err: {err}");

    // Adding tokens.txt makes it pass.
    std::fs::write(dir.join("tokens.txt"), b"tok 0\n").unwrap();
    assert!(default_trial_load(&dir, &manifest).is_ok());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn last_owner_demotion_blocked_when_require_token_enabled() {
    let dir = temp_dir("last-owner");
    let store = Store::open(&dir, false).unwrap();
    let t1 = mint_token();
    let id1 = store
        .insert_token_ex("owner1", &t1, &["owner"], "console", "test", "")
        .unwrap();
    store.set_kv(KV_REQUIRE_TOKEN, "true").unwrap();

    let err = store
        .update_token_guarded(id1, Some(vec!["memory:read".into()]), None, None, true)
        .unwrap_err();
    assert!(matches!(err, StoreError::LastOwnerToken));

    // Adding a second owner allows demoting the first.
    let t2 = mint_token();
    store
        .insert_token_ex("owner2", &t2, &["owner"], "console", "test", "")
        .unwrap();
    let updated = store
        .update_token_guarded(id1, Some(vec!["memory:read".into()]), None, None, true)
        .unwrap()
        .unwrap();
    assert_eq!(updated.scopes, vec!["memory:read"]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn semantic_defaults_on_and_preserves_explicit_disable_override() {
    assert!(EmbeddingConfig::default().enabled);

    let dir = temp_dir("sem-default-on");
    let store = Arc::new(Store::open(&dir, false).unwrap());
    let mgr = PluginManager::new(Arc::clone(&store), "0.1.0", false);
    assert!(mgr.is_enabled("semantic"));

    mgr.disable("semantic").unwrap();
    drop(mgr);

    let mgr2 = PluginManager::new(Arc::clone(&store), "0.1.0", false);
    assert!(!mgr2.is_enabled("semantic"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cloud_asr_and_funnel_strictly_require_explicit_consent() {
    let cfg = CloudAsrConfig {
        base_url: "https://api.example.com/v1".into(),
        model: "whisper-1".into(),
        api_key: "sk-x".into(),
        language: None,
        cloud_consent: false,
    };
    assert!(cfg.validate().unwrap_err().message.contains("cloud_consent"));

    let err_consent = set_tailscale_funnel(8766, true, false, true).unwrap_err();
    assert!(format!("{err_consent:?}").contains("ConsentRequired"));

    let err_tok = set_tailscale_funnel(8766, true, true, false).unwrap_err();
    assert!(format!("{err_tok:?}").contains("TokenRequired"));
}

#[test]
fn voiceprint_ffi_honestly_reports_missing_dependency() {
    let dir = temp_dir("vp-missing");
    let vp = SherpaFfiVoiceprintProvider::new(Some(dir.clone()));
    assert!(!vp.is_available());
    let err = vp.enroll_pcm(&vec![0u8; 32000]).unwrap_err();
    assert!(err.contains("missing_dependency"), "got: {err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn discover_asr_model_prefers_active_resource_pack() {
    let dir = temp_dir("asr-res-discover");
    let pack_src = temp_dir("asr-pack-src");
    std::fs::write(pack_src.join("model.int8.onnx"), b"onnx-pack").unwrap();
    std::fs::write(pack_src.join("tokens.txt"), b"a 0\n").unwrap();

    let store = Store::open(&dir, false).unwrap();
    let (pkcs8, pub_hex) = generate_ed25519_keypair().unwrap();
    add_trusted_key(&store, "k-asr", &pub_hex, "ASR").unwrap();
    let (sha, sz) = memobaton_core::resources::directory_sha256(&pack_src).unwrap();
    let mut manifest = ResourceManifest {
        id: "asr-res".into(),
        version: "1.0.0".into(),
        kind: "asr".into(),
        engine: "sherpa-onnx".into(),
        platform: "any".into(),
        arch: "any".into(),
        sha256: sha,
        size_bytes: sz,
        min_free_bytes: Some(1024),
        key_id: "k-asr".into(),
        signature: String::new(),
        model_signature: String::new(),
        entry_file: "model.int8.onnx".into(),
    };
    manifest.signature = sign_manifest(&manifest, &pkcs8).unwrap();
    install_resource_pack(
        &store,
        &manifest,
        ResourceSource::LocalDir(&pack_src),
        &CheckOptions::strict(),
        default_trial_load,
    )
    .unwrap();

    let found = discover_asr_model(None, Some(&dir)).unwrap();
    assert!(found.dir().to_string_lossy().contains("resources"));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&pack_src);
}

#[test]
fn segment_edit_records_history_and_invalidates_vector() {
    let dir = temp_dir("seg-edit");
    let store = Store::open(&dir, false).unwrap();
    let src_id = store.ensure_source("mic-a", "mic").unwrap();
    store
        .with_conn(|conn| {
            ensure_semantic_schema(conn)?;
            conn.execute(
                "INSERT INTO segments(source_id, started_at, ended_at, text) VALUES (?1, '2026-12-25T00:00:00Z', '2026-12-25T00:00:02Z', '原始转写文本')",
                rusqlite::params![src_id],
            )?;
            let sid = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO semantic_vectors(kind, ref_id, scope, source, model_signature, dims, content_hash, vector_blob, updated_at)
                 VALUES ('segment', ?1, '', 'mic-a', 'm1', 1, 'h1', X'0000803F', '2026-12-25T00:00:00Z')",
                rusqlite::params![sid.to_string()],
            )?;
            Ok(())
        })
        .unwrap();

    let (updated, edit_id) = store
        .update_segment_text(1, "修正后的转写文本", "owner", "typo")
        .unwrap()
        .unwrap();
    assert_eq!(updated.text, "修正后的转写文本");
    assert!(edit_id > 0);
    let history = store.list_segment_edits(1).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["previous_text"], "原始转写文本");

    let vec_cnt: i64 = store
        .with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM semantic_vectors WHERE kind='segment' AND ref_id='1'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(vec_cnt, 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn guided_settings_watchlist_catalog_and_advertised_hosts() {
    let dir = temp_dir("guided-core");
    let store = Store::open(&dir, false).unwrap();

    let saved = save_guided_settings(
        &store,
        &GuidedSettings {
            auto_organize: true,
            item_wait_minutes: 10,
            voice_silence_secs: 90,
            audio_retention_days: 14,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(load_guided_settings(&store), saved);

    // Watchlist returns zero fake items on empty DB.
    assert!(list_watchlist(&store, 10).is_empty());

    // Real observation memory appears and can be dismissed.
    let mid = store
        .insert_memory("src", "system", "observation", "remember dentist", None, chrono::Utc::now())
        .unwrap();
    let wl = list_watchlist(&store, 10);
    assert_eq!(wl.len(), 1);
    let wid = format!("memory:{mid}");
    assert!(dismiss_watchlist_item(&store, &wid).unwrap());
    assert!(list_watchlist(&store, 10).is_empty());

    // Catalog honest metadata.
    let cat = build_model_catalog(&store, Some("zh"));
    assert_eq!(cat["models"].as_array().unwrap().len(), 4);
    assert!(cat["models"].as_array().unwrap().iter().any(|m|m["kind"]=="segmentation"));

    // Advertised URLs host extraction.
    let urls = save_advertised_urls(&store, vec!["https://demo.ts.net/".into()]).unwrap();
    assert_eq!(urls, vec!["https://demo.ts.net"]);
    assert_eq!(advertised_hostnames(&urls), vec!["demo.ts.net"]);

    let _ = std::fs::remove_dir_all(&dir);
}
