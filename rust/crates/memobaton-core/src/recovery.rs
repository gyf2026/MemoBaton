//! Consistent SQLite backup, integrity verification, and isolated restore.
//!
//! Backups never copy `.secrets/` or `.sync_secrets/` directories and refuse to
//! snapshot databases that contain plaintext credentials in `app_kv`.

use crate::store::{generate_uuid_v4, to_iso, Store, StoreError, KV_INSTANCE_ID, SCHEMA_VERSION};
use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const REQUIRED_TABLES: &[&str] = &[
    "sources",
    "segments",
    "memories",
    "audio",
    "tokens",
    "agent_materials",
    "agent_todos",
];

const SQLITE_MAGIC: &[u8; 16] = b"SQLite format 3\0";
const SQLITE_HEADER_MIN_BYTES: u64 = 100;

const SECRET_CONFIG_KV_KEYS: &[&str] = &["llm.config", "llm.backup_config", "semantic.config.v1"];
const SECRET_FIELD_NAMES: &[&str] = &[
    "api_key",
    "apiKey",
    "bearer_token",
    "sync_token",
    "access_token",
    "refresh_token",
    "private_key",
    "password",
    "secret",
];
const SECRET_KV_SUFFIXES: &[&str] = &[
    ".api_key",
    ".bearer_token",
    ".access_token",
    ".refresh_token",
    ".private_key",
    ".password",
];

fn default_reauth_notes() -> Vec<String> {
    vec![
        "All pre-restore bearer tokens and unclaimed pairing links were revoked on restore; re-issue credentials via `pair-local` or `token create` before clients reconnect.".into(),
        "Model API keys stored in .secrets/ are excluded from backups; re-enter them in Settings if cloud models are enabled.".into(),
        "Sync peer bearer tokens stored in .sync_secrets/ are excluded from backups; re-authenticate remote sync peers before syncing.".into(),
        "Active OAuth and host login sessions are not persisted across restore; database token rows, sources, and token.sources.* metadata remain preserved.".into(),
        "SQLite-only snapshots preserve audio rows, recording_receipts, and audio_transcription_queue metadata, not raw audio files.".into(),
    ]
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupCounts {
    pub memories: i64,
    pub segments: i64,
    pub audio: i64,
    pub agent_materials: i64,
    pub agent_todos: i64,
    pub tokens: i64,
    #[serde(default)]
    pub recording_receipts: i64,
    #[serde(default)]
    pub audio_transcription_queue: i64,
    #[serde(default)]
    pub projects: i64,
    #[serde(default)]
    pub project_bindings: i64,
    #[serde(default)]
    pub memory_edits: i64,
    #[serde(default)]
    pub agent_fact_edits: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupManifest {
    #[serde(default)]
    pub includes_audio: bool,
    pub backup_id: String,
    pub filename: String,
    pub path: String,
    pub created_at: String,
    pub schema_version: i32,
    pub size_bytes: u64,
    pub sha256: String,
    pub instance_id: String,
    pub secrets_included: bool,
    pub counts: BackupCounts,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupVerification {
    #[serde(default)]
    pub includes_audio: bool,
    pub path: String,
    pub schema_version: i32,
    pub instance_id: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub checksum_matched: Option<bool>,
    pub quick_check_ok: bool,
    pub foreign_key_ok: bool,
    pub counts: BackupCounts,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoreReport {
    #[serde(default)]
    pub includes_audio: bool,
    pub destination_dir: String,
    pub db_path: String,
    pub schema_version: i32,
    pub instance_id: String,
    pub counts: BackupCounts,
    pub secrets_restored: bool,
    pub reauth_required: bool,
    #[serde(default)]
    pub reauth_notes: Vec<String>,
}

/// Create a transactionally consistent backup snapshot inside `backup_dir`.
///
/// Uses SQLite `VACUUM INTO ?1`, validates integrity and foreign keys, verifies
/// no plaintext API keys or sync bearer secrets exist in `app_kv`, sets `0o600`
/// permissions on Unix, and writes a `<stem>.meta.json` sidecar manifest.
pub fn create_backup(store: &Store, backup_dir: &Path) -> Result<BackupManifest, StoreError> {
    create_backup_with_audio(store, backup_dir, false)
}

// Store one bounded WAV per row in the snapshot so a single file is portable.
// The live schema never needs to keep a second audio copy.
pub fn create_backup_with_audio(
    store: &Store,
    backup_dir: &Path,
    include_audio: bool,
) -> Result<BackupManifest, StoreError> {
    if !store.db_path.is_file() {
        return Err(StoreError::Io("source database file does not exist".into()));
    }
    ensure_private_dir(backup_dir)?;

    let now = Utc::now();
    let short_id = &generate_uuid_v4()[..8];
    let stamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let backup_id = format!("{stamp}-{short_id}");
    let filename = format!("memobaton-backup-{backup_id}.sqlite3");
    let final_path = backup_dir.join(&filename);
    let temp_path = backup_dir.join(format!(".tmp-{filename}"));
    let _temp_guard = RemoveFileOnDrop(Some(temp_path.clone()));

    let flags = if store.read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX
    };
    let src_conn = Connection::open_with_flags(&store.db_path, flags)?;
    src_conn.busy_timeout(Duration::from_secs(5))?;
    src_conn.execute_batch("PRAGMA trusted_schema = OFF;")?;

    // Check before exporting so plaintext secrets are never written into backup_dir.
    assert_no_plaintext_secrets(&src_conn)?;

    let temp_str = temp_path
        .to_str()
        .ok_or_else(|| StoreError::Io("backup path must be valid UTF-8".into()))?;
    src_conn.execute("VACUUM INTO ?1", params![temp_str])?;
    drop(src_conn);

    set_private_file_perms(&temp_path)?;

    if include_audio {
        let mut db = Connection::open(&temp_path)?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA journal_mode=DELETE;")?;
        let tx = db.transaction()?;
        tx.execute_batch("CREATE TABLE backup_wav(audio_id INTEGER PRIMARY KEY,receipt TEXT NOT NULL,sha256 TEXT NOT NULL,wav BLOB NOT NULL)")?;
        {
            let mut query=tx.prepare("SELECT a.id,a.path,r.digest FROM audio a LEFT JOIN recording_receipts r ON r.audio_id=a.id AND r.source_id=a.source_id AND r.deleted_at IS NULL")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                let path = crate::store::resolve_safe_audio_path(
                    &store.audio_dir,
                    &row.get::<_, String>(1)?,
                )
                .ok()
                .flatten()
                .ok_or_else(|| StoreError::Io(format!("recording {id} unavailable")))?;
                if fs::metadata(&path)?.len() > MAX_WAV {
                    return Err(StoreError::Io("oversized recording".into()));
                }
                let bytes = fs::read(path)?;
                let receipt: String = row.get(2)?;
                tx.execute(
                    "INSERT INTO backup_wav VALUES(?,?,?,?)",
                    params![id, receipt, hex::encode(Sha256::digest(&bytes)), bytes],
                )?;
            }
        }
        tx.commit()?;
    }
    let verification = verify_snapshot_internal(&temp_path, None)?;

    fs::rename(&temp_path, &final_path)?;
    let _ = set_private_file_perms(&final_path);

    let manifest = BackupManifest {
        includes_audio: verification.includes_audio,
        backup_id,
        filename,
        path: final_path.to_string_lossy().into_owned(),
        created_at: to_iso(now),
        schema_version: verification.schema_version,
        size_bytes: verification.size_bytes,
        sha256: verification.sha256,
        instance_id: verification.instance_id,
        secrets_included: false,
        counts: verification.counts,
    };

    let sidecar_path = sidecar_path_for(&final_path);
    write_sidecar_atomic(&sidecar_path, &manifest)?;

    // Disarm cleanup after successful publish.
    std::mem::forget(_temp_guard);
    Ok(manifest)
}

/// List backups inside `backup_dir`, sorted newest first.
/// Missing `backup_dir` returns `Ok(vec![])`.
pub fn list_backups(backup_dir: &Path) -> Result<Vec<BackupManifest>, StoreError> {
    if !backup_dir.exists() {
        return Ok(Vec::new());
    }
    let mut manifests = Vec::new();
    for entry in fs::read_dir(backup_dir)? {
        let entry = entry?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".sqlite3") || !path.is_file() {
            continue;
        }
        let sidecar = sidecar_path_for(&path);
        if sidecar.is_file() {
            if let Ok(raw) = fs::read_to_string(&sidecar) {
                if let Ok(mut manifest) = serde_json::from_str::<BackupManifest>(&raw) {
                    manifest.path = path.to_string_lossy().into_owned();
                    manifest.filename = name.to_string();
                    manifests.push(manifest);
                    continue;
                }
            }
        }
        if let Ok(v) = verify_snapshot_internal(&path, None) {
            let meta = fs::metadata(&path)?;
            let created_at = meta
                .modified()
                .ok()
                .map(|t| to_iso(chrono::DateTime::<Utc>::from(t)))
                .unwrap_or_default();
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(name)
                .to_string();
            manifests.push(BackupManifest {
                includes_audio: v.includes_audio,
                backup_id: stem,
                filename: name.to_string(),
                path: path.to_string_lossy().into_owned(),
                created_at,
                schema_version: v.schema_version,
                size_bytes: v.size_bytes,
                sha256: v.sha256,
                instance_id: v.instance_id,
                secrets_included: false,
                counts: v.counts,
            });
        }
    }
    manifests.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.filename.cmp(&a.filename))
    });
    Ok(manifests)
}

/// Verify a backup snapshot read-only with `PRAGMA trusted_schema = OFF`.
/// Checks SQLite header, `user_version`, required tables, `quick_check`,
/// `foreign_key_check`, absence of plaintext secrets, and sidecar SHA-256 /
/// size / schema / instance metadata when `<stem>.meta.json` exists.
pub fn verify_backup(snapshot_path: &Path) -> Result<BackupVerification, StoreError> {
    let sidecar = sidecar_path_for(snapshot_path);
    let expected = if sidecar.is_file() {
        let raw = fs::read_to_string(&sidecar)?;
        let manifest: BackupManifest = serde_json::from_str(&raw)
            .map_err(|e| StoreError::Io(format!("invalid backup manifest sidecar: {e}")))?;
        Some(manifest)
    } else {
        None
    };
    verify_snapshot_internal(snapshot_path, expected.as_ref())
}

/// Restore a validated snapshot into a fresh, non-existing `destination_dir`.
///
/// Never overwrites an existing directory or symlink, never restores secrets,
/// resets `runtime_status` so the source heartbeat does not look active, and
/// cleans up staging completely on any failure without creating `destination_dir`.
pub fn restore_snapshot(
    snapshot_path: &Path,
    destination_dir: &Path,
) -> Result<RestoreReport, StoreError> {
    if !snapshot_path.is_file() {
        return Err(StoreError::Io("backup snapshot file not found".into()));
    }
    if destination_dir.symlink_metadata().is_ok() {
        return Err(StoreError::Io(
            "restore destination already exists; refusing to overwrite".into(),
        ));
    }
    let parent = destination_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| StoreError::Io("restore destination must have a parent directory".into()))?;
    if !parent.is_dir() {
        return Err(StoreError::Io(
            "restore destination parent directory does not exist".into(),
        ));
    }

    // Fail fast before staging if the snapshot or its sidecar is invalid/corrupt.
    let verified = verify_backup(snapshot_path)?;

    // Verify filename compatibility when restoring named snapshots; accept both
    // `memobaton-backup-*.sqlite3` and legacy `memophin-backup-*.sqlite3` (and direct paths).
    let _snapshot_name = snapshot_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let staging_dir = parent.join(format!(".memobaton-restore-{}", generate_uuid_v4()));
    create_private_dir(&staging_dir)?;
    let mut staging_guard = RemoveDirOnDrop(Some(staging_dir.clone()));

    let staged_db = staging_dir.join("memobaton.sqlite3");
    let staged_audio = staging_dir.join("audio");
    create_private_dir(&staged_audio)?;

    fs::copy(snapshot_path, &staged_db)?;
    set_private_file_perms(&staged_db)?;

    if sha256_file(&staged_db)? != verified.sha256 {
        return Err(StoreError::Io("snapshot changed during restore".into()));
    }
    // Validate the copied database and reset live host heartbeat metadata.
    let (schema_version, instance_id, counts) = {
        let conn = Connection::open_with_flags(
            &staged_db,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA foreign_keys = ON;")?;

        let version = check_schema_and_tables(&conn)?;
        run_integrity_checks(&conn)?;
        assert_no_plaintext_secrets(&conn)?;

        let now = to_iso(Utc::now());
        let tx = conn.unchecked_transaction()?;
        if verified.includes_audio {
            check_wavs(&tx, Some(&staged_audio))?;
            tx.execute_batch("DROP TABLE backup_wav;")?;
        }
        if table_exists(&tx, "runtime_status")? {
            tx.execute("DELETE FROM runtime_status", [])?;
            tx.execute(
                "INSERT INTO runtime_status(key, value_json, updated_at) VALUES (?, ?, ?)",
                params!["serve", r#"{"stopped":true}"#, &now],
            )?;
        }
        if table_exists(&tx, "tokens")? {
            tx.execute(
                "UPDATE tokens SET revoked_at = ?1 WHERE revoked_at IS NULL OR revoked_at = ''",
                params![&now],
            )?;
        }
        if table_exists(&tx, "pairing_links")? {
            tx.execute(
                "UPDATE pairing_links SET cancelled_at = ?1 WHERE claimed_at IS NULL AND (cancelled_at IS NULL OR cancelled_at = '')",
                params![&now],
            )?;
        }
        if table_exists(&tx, "center_invites")? {
            tx.execute(
                "UPDATE center_invites SET cancelled_at = ?1 WHERE claimed_at IS NULL AND (cancelled_at IS NULL OR cancelled_at = '')",
                params![&now],
            )?;
        }
        if table_exists(&tx, "center_members")? {
            tx.execute("DELETE FROM center_members", [])?;
        }
        let _ = tx.execute("DELETE FROM center_group", []);
        crate::center_sync::clear_center_sync_tables(&tx)?;
        crate::center_organize::clear_center_organize_tables(&tx)?;
        tx.commit()?;

        if verified.includes_audio {
            conn.execute_batch("VACUUM")?;
        }
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            r.get::<_, i32>(0)
        });
        let instance_id = read_instance_id(&conn)?;
        let counts = read_backup_counts(&conn)?;
        (version, instance_id, counts)
    };

    // Ensure final database permissions remain private (and clean up WAL/SHM if created).
    set_private_file_perms(&staged_db)?;
    for suffix in ["-wal", "-shm"] {
        let side = PathBuf::from(format!("{}{suffix}", staged_db.display()));
        if side.is_file() {
            let _ = set_private_file_perms(&side);
        }
    }

    if destination_dir.symlink_metadata().is_ok() {
        return Err(StoreError::Io(
            "restore destination already exists; refusing to overwrite".into(),
        ));
    }
    fs::rename(&staging_dir, destination_dir)?;
    staging_guard.disarm();

    let final_db = destination_dir.join("memobaton.sqlite3");
    let mut notes = default_reauth_notes();
    if verified.includes_audio {
        notes.retain(|n| !n.starts_with("SQLite-only"));
    }
    Ok(RestoreReport {
        includes_audio: verified.includes_audio,
        destination_dir: destination_dir.to_string_lossy().into_owned(),
        db_path: final_db.to_string_lossy().into_owned(),
        schema_version,
        instance_id,
        counts,
        secrets_restored: false,
        reauth_required: true,
        reauth_notes: notes,
    })
}

fn verify_snapshot_internal(
    snapshot_path: &Path,
    expected: Option<&BackupManifest>,
) -> Result<BackupVerification, StoreError> {
    if !snapshot_path.is_file() {
        return Err(StoreError::Io("backup snapshot file not found".into()));
    }
    let meta = fs::metadata(snapshot_path)?;
    let size_bytes = meta.len();
    if size_bytes < SQLITE_HEADER_MIN_BYTES {
        return Err(StoreError::Io(format!(
            "backup file is empty or truncated ({size_bytes} bytes)"
        )));
    }
    let mut header = [0u8; 16];
    {
        let mut f = File::open(snapshot_path)?;
        f.read_exact(&mut header)?;
    }
    if &header != SQLITE_MAGIC {
        return Err(StoreError::Io(
            "backup file is not a valid SQLite 3 database".into(),
        ));
    }

    let sha256 = sha256_file(snapshot_path)?;

    let checksum_matched = match expected {
        Some(manifest) => {
            if manifest.size_bytes != size_bytes {
                return Err(StoreError::Io(format!(
                    "backup size mismatch: expected {} bytes, got {size_bytes} bytes",
                    manifest.size_bytes
                )));
            }
            let matched = sha256.eq_ignore_ascii_case(manifest.sha256.trim());
            if !matched {
                return Err(StoreError::Io("backup SHA-256 checksum mismatch".into()));
            }
            Some(true)
        }
        None => None,
    };

    let conn = open_readonly_safe(snapshot_path)?;
    let schema_version = check_schema_and_tables(&conn)?;
    run_integrity_checks(&conn)?;
    assert_no_plaintext_secrets(&conn)?;
    let instance_id = read_instance_id(&conn)?;

    if let Some(manifest) = expected {
        if manifest.schema_version != schema_version {
            return Err(StoreError::Io(format!(
                "backup schema_version mismatch: manifest {}, database {schema_version}",
                manifest.schema_version
            )));
        }
        if !manifest.instance_id.is_empty() && manifest.instance_id != instance_id {
            return Err(StoreError::Io(
                "backup instance_id mismatch against manifest sidecar".into(),
            ));
        }
    }

    let counts = read_backup_counts(&conn)?;

    let includes_audio = table_exists(&conn, "backup_wav")?;
    if expected.is_some_and(|e| e.includes_audio != includes_audio) {
        return Err(StoreError::Io("audio manifest mismatch".into()));
    }
    if includes_audio {
        check_wavs(&conn, None)?;
    }
    Ok(BackupVerification {
        includes_audio,
        path: snapshot_path.to_string_lossy().into_owned(),
        schema_version,
        instance_id,
        size_bytes,
        sha256,
        checksum_matched,
        quick_check_ok: true,
        foreign_key_ok: true,
        counts,
    })
}

const MAX_WAV: u64 = crate::audio::MAX_RECORDING_BYTES as u64 + 44;

fn check_wavs(db: &Connection, dest: Option<&Path>) -> Result<(), StoreError> {
    let fail = || StoreError::Io("invalid recording or receipt in backup".into());
    let expected: i64 = db.query_row("SELECT count(*) FROM audio", [], |r| r.get(0))?;
    if db.query_row("SELECT count(*) FROM backup_wav", [], |r| {
        r.get::<_, i64>(0)
    })? != expected
    {
        return Err(fail());
    }
    let mut q = db.prepare(
        "SELECT a.path, b.sha256, b.wav, a.duration_s, r.pcm_sha256, a.started_at, r.digest
         FROM audio a JOIN backup_wav b ON b.audio_id = a.id
         JOIN (SELECT audio_id, source_id, digest, pcm_sha256 FROM recording_receipts
               WHERE deleted_at IS NULL GROUP BY audio_id HAVING count(*) = 1) r
           ON r.audio_id = a.id AND r.source_id = a.source_id AND r.digest = b.receipt
         WHERE length(b.wav) <= ?",
    )?;
    let mut rows = q.query([MAX_WAV])?;
    let mut checked = 0;
    while let Some(row) = rows.next()? {
        let name: String = row.get(0)?;
        if name.is_empty()
            || name.trim() != name
            || name.contains(['/', '\\', ':', '\0'])
            || !name.ends_with(".wav")
        {
            return Err(fail());
        }
        let wav: Vec<u8> = row.get(2)?;
        if hex::encode(Sha256::digest(&wav)) != row.get::<_, String>(1)? {
            return Err(fail());
        }
        let pcm = crate::audio::decode_wav_pcm16_mono_16k(&wav).map_err(|_| fail())?;
        if pcm.is_empty() || (crate::audio::duration_s(&pcm) - row.get::<_, f64>(3)?).abs() > 0.001
        {
            return Err(fail());
        }
        // A snapshot checksum alone cannot detect an already swapped source WAV.
        let matches_upload = match row.get::<_, Option<String>>(4)? {
            Some(hash) => hash == hex::encode(Sha256::digest(&pcm)),
            // Only accept a receipt without a PCM hash if its original digest is reproducible.
            None => crate::audio::recording_digest(&row.get::<_, String>(5)?, &pcm)
                == row.get::<_, String>(6)?,
        };
        if !matches_upload {
            return Err(fail());
        }
        if let Some(dir) = dest {
            let path = crate::store::resolve_safe_new_audio_path(dir, &name).map_err(|_| fail())?;
            let mut out = File::options().write(true).create_new(true).open(&path)?;
            set_private_file_perms(&path)?;
            out.write_all(&wav)?;
            out.sync_all()?;
        }
        checked += 1;
    }
    if checked != expected {
        return Err(fail());
    }
    Ok(())
}

fn open_readonly_safe(path: &Path) -> Result<Connection, StoreError> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA trusted_schema = OFF;")?;
    Ok(conn)
}

fn check_schema_and_tables(conn: &Connection) -> Result<i32, StoreError> {
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(StoreError::Io(format!(
            "unsupported backup schema version: {version} (supported 1..={SCHEMA_VERSION})"
        )));
    }
    let mut missing = Vec::new();
    for table in REQUIRED_TABLES {
        if !table_exists(conn, table)? {
            missing.push(*table);
        }
    }
    if !missing.is_empty() {
        return Err(StoreError::Io(format!(
            "backup missing required tables: {}",
            missing.join(", ")
        )));
    }
    Ok(version)
}

fn run_integrity_checks(conn: &Connection) -> Result<(), StoreError> {
    let mut qc_stmt = conn.prepare("PRAGMA quick_check")?;
    let qc_rows: Vec<String> = qc_stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if qc_rows.as_slice() != ["ok"] {
        return Err(StoreError::Io(format!(
            "backup quick_check failed: {}",
            qc_rows.join("; ")
        )));
    }
    let mut fk_stmt = conn.prepare("PRAGMA foreign_key_check")?;
    let fk_exists = fk_stmt.exists([])?;
    if fk_exists {
        return Err(StoreError::Io(
            "backup foreign_key_check failed: dangling references present".into(),
        ));
    }
    Ok(())
}

fn assert_no_plaintext_secrets(conn: &Connection) -> Result<(), StoreError> {
    if table_exists(conn, "tokens")? && table_has_column(conn, "tokens", "secret")? {
        let leaked_tokens: i64 = conn.query_row(
            "SELECT COUNT(*) FROM tokens WHERE COALESCE(TRIM(secret), '') <> ''",
            [],
            |r| r.get(0),
        )?;
        if leaked_tokens > 0 {
            return Err(StoreError::Io(
                "refusing backup: plaintext token secret found in tokens.secret".into(),
            ));
        }
    }
    if !table_exists(conn, "app_kv")? {
        return Ok(());
    }
    let mut stmt = conn.prepare("SELECT key, value FROM app_kv")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (key, value) = row?;
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower_key = key.to_ascii_lowercase();
        if lower_key.contains("sync_secret")
            || lower_key.contains("sync.token")
            || lower_key.contains("sync.bearer")
            || lower_key.contains("oauth.secret")
            || lower_key.contains("pairing.secret")
            || SECRET_KV_SUFFIXES.iter().any(|s| lower_key.ends_with(s))
        {
            return Err(StoreError::Io(format!(
                "refusing backup: plaintext secret found in app_kv key '{key}'"
            )));
        }
        if SECRET_CONFIG_KV_KEYS.contains(&key.as_str()) {
            if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
                if let Some(field) = find_nonempty_secret_field(&parsed) {
                    return Err(StoreError::Io(format!(
                        "refusing backup: plaintext secret field '{field}' found in app_kv key '{key}'"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn find_nonempty_secret_field(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if SECRET_FIELD_NAMES.contains(&k.as_str()) {
                    if let Some(s) = v.as_str() {
                        if !s.trim().is_empty() {
                            return Some(k.clone());
                        }
                    }
                }
                if let Some(nested) = find_nonempty_secret_field(v) {
                    return Some(format!("{k}.{nested}"));
                }
            }
            None
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(nested) = find_nonempty_secret_field(item) {
                    return Some(nested);
                }
            }
            None
        }
        _ => None,
    }
}

fn read_instance_id(conn: &Connection) -> Result<String, StoreError> {
    if !table_exists(conn, "app_kv")? {
        return Ok(String::new());
    }
    Ok(conn
        .query_row(
            "SELECT value FROM app_kv WHERE key = ?",
            params![KV_INSTANCE_ID],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .unwrap_or_default())
}

fn read_backup_counts(conn: &Connection) -> Result<BackupCounts, StoreError> {
    let count = |table: &str| -> i64 {
        let sql = format!("SELECT COUNT(*) FROM \"{table}\"");
        conn.query_row(&sql, [], |r| r.get(0)).unwrap_or(0)
    };
    Ok(BackupCounts {
        memories: count("memories"),
        segments: count("segments"),
        audio: count("audio"),
        agent_materials: count("agent_materials"),
        agent_todos: count("agent_todos"),
        tokens: count("tokens"),
        recording_receipts: count("recording_receipts"),
        audio_transcription_queue: count("audio_transcription_queue"),
        projects: count("projects"),
        project_bindings: count("project_bindings"),
        memory_edits: count("memory_edits"),
        agent_fact_edits: count("agent_fact_edits"),
    })
}

fn table_has_column(conn: &Connection, table: &str, col: &str) -> Result<bool, StoreError> {
    let sql = format!("PRAGMA table_info(\"{table}\")");
    let mut stmt = conn.prepare(&sql)?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(cols.iter().any(|c| c == col))
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool, StoreError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?",
            params![table],
            |r| r.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

fn sidecar_path_for(snapshot_path: &Path) -> PathBuf {
    snapshot_path.with_extension("meta.json")
}

fn write_sidecar_atomic(sidecar_path: &Path, manifest: &BackupManifest) -> Result<(), StoreError> {
    let parent = sidecar_path
        .parent()
        .ok_or_else(|| StoreError::Io("invalid sidecar path".into()))?;
    let tmp = parent.join(format!(".tmp-{}.meta.json", generate_uuid_v4()));
    let data = serde_json::to_vec_pretty(manifest)
        .map_err(|e| StoreError::Io(format!("serialize backup manifest failed: {e}")))?;
    let mut opts = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.write(true).create_new(true).open(&tmp)?;
    let write_res = (|| {
        file.write_all(&data)?;
        file.sync_all()?;
        Ok::<(), std::io::Error>(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    drop(file);
    if let Err(e) = fs::rename(&tmp, sidecar_path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    let _ = set_private_file_perms(sidecar_path);
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, StoreError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn ensure_private_dir(dir: &Path) -> Result<(), StoreError> {
    if dir.exists() {
        if !dir.is_dir() {
            return Err(StoreError::Io(
                "backup path exists and is not a directory".into(),
            ));
        }
        return Ok(());
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    create_private_dir(dir)
}

fn create_private_dir(dir: &Path) -> Result<(), StoreError> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    Ok(())
}

fn set_private_file_perms(path: &Path) -> Result<(), StoreError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

struct RemoveFileOnDrop(Option<PathBuf>);
impl Drop for RemoveFileOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

struct RemoveDirOnDrop(Option<PathBuf>);
impl RemoveDirOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}
impl Drop for RemoveDirOnDrop {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}
