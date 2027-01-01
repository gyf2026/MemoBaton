//! Guided-use settings, real watchlist derivation, recommended model catalog,
//! and background resource preparation job tracking.

use crate::ops;
use crate::resources::{self, current_arch, current_platform};
use crate::store::{generate_uuid_v4, to_iso, Store, StoreError};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const KV_GUIDED_SETTINGS: &str = "guided.settings.v1";
pub const KV_WATCHLIST_DISMISSED: &str = "guided.watchlist.dismissed.v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeopleScopeSettings {
    #[serde(default = "default_true")]
    pub todos: bool,
    #[serde(default = "default_true")]
    pub voice_organize: bool,
    #[serde(default = "default_true")]
    pub watchlist: bool,
}

fn default_true() -> bool {
    true
}

impl Default for PeopleScopeSettings {
    fn default() -> Self {
        Self {
            todos: true,
            voice_organize: true,
            watchlist: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuidedSettings {
    #[serde(default)]
    pub auto_organize: bool,
    #[serde(default = "default_item_wait_minutes")]
    pub item_wait_minutes: u32,
    #[serde(default = "default_voice_silence_secs")]
    pub voice_silence_secs: u32,
    #[serde(default = "default_audio_retention_days")]
    pub audio_retention_days: u32,
    #[serde(default)]
    pub people_scope: PeopleScopeSettings,
}

fn default_item_wait_minutes() -> u32 {
    5
}

fn default_voice_silence_secs() -> u32 {
    180
}

fn default_audio_retention_days() -> u32 {
    30
}

impl Default for GuidedSettings {
    fn default() -> Self {
        Self {
            auto_organize: true,
            item_wait_minutes: default_item_wait_minutes(),
            voice_silence_secs: default_voice_silence_secs(),
            audio_retention_days: default_audio_retention_days(),
            people_scope: PeopleScopeSettings::default(),
        }
    }
}

impl GuidedSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=1440).contains(&self.item_wait_minutes) {
            return Err("item_wait_minutes 必须在 1..=1440 分钟之间".into());
        }
        if !(10..=3600).contains(&self.voice_silence_secs) {
            return Err("voice_silence_secs 必须在 10..=3600 秒之间".into());
        }
        if self.audio_retention_days > 3650 {
            return Err("audio_retention_days 不能超过 3650 天（0 表示长期保留）".into());
        }
        Ok(())
    }
}

pub fn load_guided_settings(store: &Store) -> GuidedSettings {
    // Only an absent setting gets the new default. A read/parse failure must
    // never turn a previously disabled background worker back on.
    match store.get_kv(KV_GUIDED_SETTINGS) {
        Ok(None) => return GuidedSettings::default(),
        Ok(Some(raw)) => {
            if let Ok(settings) = serde_json::from_str(&raw) {
                return settings;
            }
        }
        Err(_) => {}
    }
    GuidedSettings { auto_organize: false, ..Default::default() }
}

pub fn save_guided_settings(store: &Store, settings: &GuidedSettings) -> Result<GuidedSettings, StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    settings.validate().map_err(StoreError::Io)?;
    let raw = serde_json::to_string(settings)
        .map_err(|e| StoreError::Sqlite(e.to_string()))?;
    store.set_kv(KV_GUIDED_SETTINGS, &raw)?;
    Ok(settings.clone())
}

/// An omitted voice delay must stay absent or retain the latest explicit
/// value. Merge inside SQLite so a concurrent explicit edit cannot be lost.
pub fn save_without_voice_delay(store: &Store, settings: &GuidedSettings) -> Result<GuidedSettings, StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    settings.validate().map_err(StoreError::Io)?;
    let mut patch = json!(settings);
    patch.as_object_mut().unwrap().remove("voice_silence_secs");
    store.with_conn(|conn| {
        let raw: String = conn.query_row(
            "INSERT INTO app_kv(key, value, updated_at) VALUES (?, ?, ?)
             ON CONFLICT(key) DO UPDATE SET value = json_patch(app_kv.value, excluded.value),
                 updated_at = excluded.updated_at
             RETURNING value",
            rusqlite::params![KV_GUIDED_SETTINGS, patch.to_string(), to_iso(Utc::now())],
            |row| row.get(0),
        )?;
        serde_json::from_str(&raw).map_err(|e| StoreError::Sqlite(e.to_string()))
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchlistItem {
    pub id: String,
    pub kind: String, // "todo" | "alert" | "memory"
    pub title: String,
    pub summary: String,
    pub source_ref: String,
    pub created_at: String,
    pub severity: String, // "info" | "warning" | "error"
}

fn load_dismissed_watchlist(store: &Store) -> BTreeSet<String> {
    store
        .get_kv(KV_WATCHLIST_DISMISSED)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<BTreeSet<String>>(&raw).ok())
        .unwrap_or_default()
}

pub fn dismiss_watchlist_item(store: &Store, id: &str) -> Result<bool, StoreError> {
    if store.read_only {
        return Err(StoreError::ReadOnly);
    }
    let clean = id.trim();
    if clean.is_empty() {
        return Err(StoreError::Io("watchlist item id must not be empty".into()));
    }
    let mut dismissed = load_dismissed_watchlist(store);
    let inserted = dismissed.insert(clean.to_string());
    let raw = serde_json::to_string(&dismissed)
        .map_err(|e| StoreError::Sqlite(e.to_string()))?;
    store.set_kv(KV_WATCHLIST_DISMISSED, &raw)?;
    Ok(inserted)
}

/// Derive real watchlist sticky-note items from active alerts, open todos, and
/// recent profile/summary memories. Never invents fake placeholder items.
pub fn list_watchlist(store: &Store, limit: usize) -> Vec<WatchlistItem> {
    let settings = load_guided_settings(store);
    if !settings.people_scope.watchlist {
        return Vec::new();
    }
    let dismissed = load_dismissed_watchlist(store);
    let mut items = Vec::new();

    if let Ok(alerts) = ops::list_health_alerts(store, false) {
        for a in alerts {
            let wid = format!("alert:{}", a.id);
            if dismissed.contains(&wid) {
                continue;
            }
            items.push(WatchlistItem {
                id: wid,
                kind: "alert".to_string(),
                title: a.code,
                summary: a.message,
                source_ref: a.id,
                created_at: a.updated_at,
                severity: a.severity,
            });
        }
    }

    if let Ok(todos) = store.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, title, due, COALESCE(notes, ''), updated_at
             FROM agent_todos
             WHERE status = 'open'
             ORDER BY COALESCE(due, '9999-12-31') ASC, updated_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(rusqlite::params![limit.max(1) as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }) {
        for (tid, title, due, notes, updated_at) in todos {
            let wid = format!("todo:{tid}");
            if dismissed.contains(&wid) {
                continue;
            }
            let summary = if let Some(d) = due.filter(|s| !s.trim().is_empty()) {
                if notes.trim().is_empty() {
                    format!("截止：{d}")
                } else {
                    format!("截止：{d} · {}", notes.trim())
                }
            } else {
                notes
            };
            items.push(WatchlistItem {
                id: wid,
                kind: "todo".to_string(),
                title,
                summary,
                source_ref: tid,
                created_at: updated_at,
                severity: "info".to_string(),
            });
        }
    }

    if let Ok(mems) = store.with_conn(|conn| {
        let has_del: bool = conn
            .query_row(
                "SELECT 1 FROM sqlite_schema WHERE type='table' AND name='memory_deletions'",
                [],
                |_| Ok(true),
            )
            .unwrap_or(false);
        let sql = if has_del {
            "SELECT m.id, COALESCE(m.title, ''), m.text, m.created_at
             FROM memories m
             WHERE m.kind = 'observation'
               AND NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id)
             ORDER BY m.created_at DESC
             LIMIT ?1"
        } else {
            "SELECT m.id, COALESCE(m.title, ''), m.text, m.created_at
             FROM memories m
             WHERE m.kind = 'observation'
             ORDER BY m.created_at DESC
             LIMIT ?1"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map(rusqlite::params![limit.max(1) as i64], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }) {
        for (mid, title, text, created_at) in mems {
            let wid = format!("memory:{mid}");
            if dismissed.contains(&wid) {
                continue;
            }
            let display_title = if title.trim().is_empty() {
                "记忆提醒".to_string()
            } else {
                title
            };
            items.push(WatchlistItem {
                id: wid,
                kind: "memory".to_string(),
                title: display_title,
                summary: text.chars().take(180).collect(),
                source_ref: format!("m:{mid}"),
                created_at,
                severity: "info".to_string(),
            });
        }
    }

    items.truncate(limit.clamp(1, 100));
    items
}

// ---------------------------------------------------------------------------
// Recommended Model Catalog & Background Resource Preparation Jobs
// ---------------------------------------------------------------------------

pub const BUILTIN_ASR_MODEL_ID: &str = "asr.sensevoice-small-int8";
pub const BUILTIN_VOICEPRINT_MODEL_ID: &str = "voiceprint.3dspeaker-campplus";
pub const BUILTIN_SEMANTIC_MODEL_ID: &str = "semantic.bge-small-zh-v1.5";

pub const DISK_SPACE_SAFETY_MARGIN_BYTES: u64 = 64 * 1024 * 1024; // 64 MiB

#[derive(Debug, Clone)]
pub struct BuiltinModelFile {
    pub remote_path: &'static str,
    pub local_name: &'static str,
    pub min_bytes: u64,
    pub expected_bytes: u64,
    pub sha256: &'static str,
}

#[derive(Debug, Clone)]
pub struct BuiltinModelSpec {
    pub id: &'static str,
    pub hf_repo: &'static str,
    pub rel_dir: &'static str,
    pub total_bytes: u64,
    pub files: &'static [BuiltinModelFile],
}

pub const BUILTIN_ASR_SPEC: BuiltinModelSpec = BuiltinModelSpec {
    id: BUILTIN_ASR_MODEL_ID,
    hf_repo: "csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17",
    rel_dir: "models/asr/sensevoice-small-int8",
    total_bytes: 239_549_735,
    files: &[
        BuiltinModelFile {
            remote_path: "tokens.txt",
            local_name: "tokens.txt",
            min_bytes: 10_000,
            expected_bytes: 315_894,
            sha256: "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc",
        },
        BuiltinModelFile {
            remote_path: "model.int8.onnx",
            local_name: "model.int8.onnx",
            min_bytes: 100_000_000,
            expected_bytes: 239_233_841,
            sha256: "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51",
        },
    ],
};

pub const BUILTIN_VOICEPRINT_SPEC: BuiltinModelSpec = BuiltinModelSpec {
    id: BUILTIN_VOICEPRINT_MODEL_ID,
    hf_repo: "csukuangfj/speaker-embedding-models",
    rel_dir: "models/voiceprint",
    total_bytes: 28_281_165,
    files: &[BuiltinModelFile {
        remote_path: "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
        local_name: "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
        min_bytes: 5_000_000,
        expected_bytes: 28_281_165,
        sha256: "53cab20ba8f2eb2f6e2d89ecc18e88ef3222169b61b4419cbc13666744a4574b",
    }],
};

pub const BUILTIN_SEGMENTATION_SPEC: BuiltinModelSpec = BuiltinModelSpec {
    id: "voiceprint.pyannote-segmentation-3",
    hf_repo: "csukuangfj/sherpa-onnx-pyannote-segmentation-3-0",
    rel_dir: "models/segmentation",
    total_bytes: 5_992_913,
    files: &[BuiltinModelFile {
        remote_path: "model.onnx",
        local_name: "sherpa-onnx-pyannote-segmentation-3-0.onnx",
        min_bytes: 5_000_000,
        expected_bytes: 5_992_913,
        sha256: "220ad67ca923bef2fa91f2390c786097bf305bceb5e261d4af67b38e938e1079",
    }],
};

pub const BUILTIN_SEMANTIC_SPEC: BuiltinModelSpec = BuiltinModelSpec {
    id: BUILTIN_SEMANTIC_MODEL_ID,
    hf_repo: "Xenova/bge-small-zh-v1.5",
    rel_dir: "models/semantic/bge-small-zh-v1.5",
    total_bytes: 24_120_382,
    files: &[
        BuiltinModelFile {
            remote_path: "vocab.txt",
            local_name: "vocab.txt",
            min_bytes: 50_000,
            expected_bytes: 109_540,
            sha256: "45bbac6b341c319adc98a532532882e91a9cefc0329aa57bac9ae761c27b291c",
        },
        BuiltinModelFile {
            remote_path: "onnx/model_quantized.onnx",
            local_name: "model_quantized.onnx",
            min_bytes: 10_000_000,
            expected_bytes: 24_010_842,
            sha256: "15b717c382bcb518ba457b93ea6850ede7f4f1cd8937454aa06972366cd19bcc",
        },
    ],
};

/// Probe the actual execution host before fetching weights. A file path alone
/// is not evidence that its architecture, dependencies and exports are usable.
/// This never creates an inference session or touches an audio device.
pub fn check_model_runtime(data_dir: &Path, kind: &str) -> Result<(), &'static str> {
    use crate::sherpa::{find_onnxruntime_library_with_data_dir, find_sherpa_library_with_data_dir};
    use libloading::Library;

    let (symbol, message): (&[u8], _) = match kind.trim() {
        "semantic" | "embedding" => (b"OrtGetApiBase\0", "执行端缺少可用的 ONNX Runtime，仍可检索原文"),
        "asr" | "sherpa" => (b"SherpaOnnxCreateOfflineRecognizer\0", "执行端缺少可用的 Sherpa 转写运行库，录音仍可保存"),
        "voiceprint" => (b"SherpaOnnxCreateSpeakerEmbeddingExtractor\0", "执行端缺少可用的声纹运行库，录音仍可保存"),
        "segmentation" => (b"SherpaOnnxCreateOfflineSpeakerDiarization\0", "执行端缺少可用的说话人分离运行库，可继续转写"),
        _ => return Ok(()), // Non-model packs, e.g. dictionaries.
    };
    let ort = find_onnxruntime_library_with_data_dir(Some(data_dir));
    let path = if matches!(kind.trim(), "semantic" | "embedding") {
        ort.clone()
    } else {
        find_sherpa_library_with_data_dir(Some(data_dir))
    }.ok_or(message)?;
    // SAFETY: use only the same host-controlled runtime paths as the providers.
    // Hold ORT while loading the dependent DLL. Resolve, but never call, the symbol.
    unsafe {
        let _ort = ort.as_ref().filter(|p| *p != &path).and_then(|p| Library::new(p).ok());
        let library = Library::new(path).map_err(|_| message)?;
        library.get::<*const ()>(symbol).map_err(|_| message)?;
    }
    Ok(())
}

/// Returns true when automatic background model downloads are explicitly disabled
/// (e.g. offline tests or air-gapped hosts).
pub fn auto_model_download_disabled() -> bool {
    crate::env_var_compat(
        "MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD",
        "MEMOPHIN_DISABLE_AUTO_MODEL_DOWNLOAD",
    )
    .is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Resolve ordered HuggingFace mirror endpoints (explicit mirror env first,
/// otherwise `hf-mirror.com` -> `huggingface.co`).
pub fn resolve_model_mirrors() -> Vec<String> {
    let mut out = Vec::new();
    for custom in [
        crate::env_var_compat("MEMOBATON_MODEL_MIRROR", "MEMOPHIN_MODEL_MIRROR"),
        std::env::var("HF_ENDPOINT").ok(),
    ]
    .into_iter()
    .flatten()
    {
        let clean = custom.trim().trim_end_matches('/').to_string();
        if (clean.starts_with("https://") || clean.starts_with("http://")) && !out.contains(&clean) {
            out.push(clean);
        }
    }
    for def in ["https://hf-mirror.com", "https://huggingface.co"] {
        let s = def.to_string();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

pub fn builtin_model_urls(spec: &BuiltinModelSpec, remote_path: &str) -> Vec<String> {
    resolve_model_mirrors()
        .into_iter()
        .map(|base| format!("{base}/{}/resolve/main/{remote_path}", spec.hf_repo))
        .collect()
}

/// Compute `(byte_len, lowercase_sha256_hex)` by streaming `path` in 64 KiB chunks.
pub fn sha256_file_hex(path: &Path) -> Result<(u64, String), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let meta = std::fs::metadata(path)
        .map_err(|e| format!("无法读取模型文件信息 ({}): {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("模型路径不是普通文件: {}", path.display()));
    }
    let mut file = std::fs::File::open(path)
        .map_err(|e| format!("无法打开模型文件 ({}): {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读取模型文件失败 ({}): {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((total, hex::encode(hasher.finalize())))
}

fn verify_file_integrity(
    path: &Path,
    label: &str,
    min_bytes: u64,
    expected_bytes: u64,
    expected_sha256: &str,
) -> Result<u64, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("模型文件缺失或无法访问 ({}): {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("模型路径不是普通文件: {}", path.display()));
    }
    let meta_len = meta.len();
    if expected_bytes > 0 && meta_len != expected_bytes {
        return Err(format!(
            "模型文件大小不匹配 ({label}): 实际 {meta_len} B，预期 {expected_bytes} B"
        ));
    }
    if expected_bytes == 0 && meta_len < min_bytes {
        return Err(format!(
            "模型文件过小 ({label}): 实际 {meta_len} B，最小预期 {min_bytes} B"
        ));
    }
    let expected_sha = expected_sha256.trim();
    if !expected_sha.is_empty() {
        let (actual_len, actual_sha) = sha256_file_hex(path)?;
        if expected_bytes > 0 && actual_len != expected_bytes {
            return Err(format!(
                "模型文件读取长度不匹配 ({label}): 实际 {actual_len} B，预期 {expected_bytes} B"
            ));
        }
        if !actual_sha.eq_ignore_ascii_case(expected_sha) {
            return Err(format!(
                "模型文件校验失败 ({label}): SHA-256 不匹配（实际 {actual_sha}，预期 {expected_sha}）"
            ));
        }
        return Ok(actual_len);
    }
    Ok(meta_len)
}

fn verify_spec_file(path: &Path, spec_file: &BuiltinModelFile) -> Result<u64, String> {
    verify_file_integrity(
        path,
        spec_file.local_name,
        spec_file.min_bytes,
        spec_file.expected_bytes,
        spec_file.sha256,
    )
}

/// Verify that every file in `spec` exists under `<data_dir>/<spec.rel_dir>` and
/// matches its pinned exact byte size and SHA-256 digest.
pub fn verify_builtin_model_integrity(
    data_dir: &Path,
    spec: &BuiltinModelSpec,
) -> Result<PathBuf, String> {
    let target_dir = data_dir.join(spec.rel_dir);
    if !target_dir.is_dir() {
        return Err(format!("模型目录不存在: {}", target_dir.display()));
    }
    for f in spec.files {
        let path = target_dir.join(f.local_name);
        verify_spec_file(&path, f)?;
    }
    Ok(target_dir)
}

fn check_disk_space_with_available(available: Option<u64>, needed_bytes: u64) -> Result<(), String> {
    let required = needed_bytes.saturating_add(DISK_SPACE_SAFETY_MARGIN_BYTES);
    let Some(free_bytes) = available else {
        return Ok(());
    };
    if free_bytes < required {
        return Err(format!(
            "磁盘空间不足：需要至少 {required} 字节（含 64 MiB 安全余量，约 {:.1} MB），当前可用 {free_bytes} 字节（约 {:.1} MB）",
            required as f64 / (1024.0 * 1024.0),
            free_bytes as f64 / (1024.0 * 1024.0),
        ));
    }
    Ok(())
}

/// Ensure `dir` (or its nearest existing ancestor) has at least
/// `needed_bytes + 64 MiB` of free space.
pub fn check_disk_space_for_bytes(dir: &Path, needed_bytes: u64) -> Result<(), String> {
    let mut probe = dir;
    while !probe.exists() {
        match probe.parent() {
            Some(p) if !p.as_os_str().is_empty() => probe = p,
            _ => break,
        }
    }
    let free = std::env::var("MEMOBATON_TEST_FORCE_FREE_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .or_else(|| resources::available_disk_bytes(probe));
    check_disk_space_with_available(free, needed_bytes)
}

/// Remove a staging directory cleanly, ignoring `NotFound`.
pub fn cleanup_staging_dir(staging_dir: &Path) {
    if let Err(e) = std::fs::remove_dir_all(staging_dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            let _ = e;
        }
    }
}

struct StagingDirGuard {
    path: PathBuf,
    armed: bool,
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if self.armed {
            cleanup_staging_dir(&self.path);
        }
    }
}

fn copy_or_hardlink_file(src: &Path, dest: &Path) -> Result<(), String> {
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    if std::fs::hard_link(src, dest).is_ok() {
        return Ok(());
    }
    std::fs::copy(src, dest)
        .map(|_| ())
        .map_err(|e| format!("复制已有模型文件到暂存目录失败 ({} -> {}): {e}", src.display(), dest.display()))
}

fn move_file_with_fallback(src: &Path, dest: &Path) -> Result<(), String> {
    match std::fs::rename(src, dest) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            let parent = dest
                .parent()
                .ok_or_else(|| format!("无效的目标模型路径: {}", dest.display()))?;
            let tmp_name = format!(
                ".{}.tmp.{}",
                dest.file_name().and_then(|n| n.to_str()).unwrap_or("model"),
                &generate_uuid_v4()[..12]
            );
            let tmp_dest = parent.join(tmp_name);
            let copy_res = (|| -> Result<(), String> {
                let mut reader = std::fs::File::open(src)
                    .map_err(|e| format!("打开暂存模型文件失败 ({}): {e}", src.display()))?;
                let mut writer = std::fs::File::create(&tmp_dest)
                    .map_err(|e| format!("创建目标临时文件失败 ({}): {e}", tmp_dest.display()))?;
                std::io::copy(&mut reader, &mut writer)
                    .map_err(|e| format!("复制模型文件失败 ({}): {e}", dest.display()))?;
                writer
                    .sync_all()
                    .map_err(|e| format!("刷新模型文件失败 ({}): {e}", tmp_dest.display()))?;
                drop(writer);
                std::fs::rename(&tmp_dest, dest)
                    .map_err(|e| format!("替换目标模型文件失败 ({}): {e}", dest.display()))?;
                let _ = std::fs::remove_file(src);
                Ok(())
            })();
            if copy_res.is_err() {
                let _ = std::fs::remove_file(&tmp_dest);
            }
            copy_res.map_err(|fallback_err| {
                format!("移动模型文件失败 (rename: {rename_err}; fallback: {fallback_err})")
            })
        }
    }
}

fn rollback_promotion(backups: &[(PathBuf, PathBuf)], installed_new: &[PathBuf]) {
    for p in installed_new {
        let _ = std::fs::remove_file(p);
    }
    for (dest, bak) in backups.iter().rev() {
        let _ = std::fs::rename(bak, dest);
    }
}

/// Download a single model file atomically to `dest` (via `<dest>.part`), trying
/// mirror URLs in order and verifying size and optional SHA-256 digest before rename.
pub(crate) async fn download_file_verified_with_mirrors(
    urls: &[String],
    dest: &Path,
    min_bytes: u64,
    expected_bytes: u64,
    expected_sha256: &str,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<u64, String> {
    use sha2::{Digest, Sha256};
    use std::io::Write;

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建模型目录失败: {e}"))?;
    }
    let expected_sha = expected_sha256.trim();
    if dest.is_file() {
        let label = dest
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("model");
        if let Ok(len) = verify_file_integrity(dest, label, min_bytes, expected_bytes, expected_sha256) {
            on_progress(len, len);
            return Ok(len);
        }
    }

    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(600))
        .redirect(reqwest::redirect::Policy::limited(8))
        .build()
        .map_err(|e| format!("创建下载客户端失败: {e}"))?;

    let part_path = dest.with_extension(format!(
        "{}.part",
        dest.extension().and_then(|e| e.to_str()).unwrap_or("bin")
    ));
    let mut last_err = String::from("没有可用的下载镜像");

    for raw_url in urls {
        let parsed = match reqwest::Url::parse(raw_url) {
            Ok(u) if matches!(u.scheme(), "https" | "http") && u.username().is_empty() && u.password().is_none() => u,
            _ => {
                last_err = format!("无效的下载地址: {raw_url}");
                continue;
            }
        };
        let mut resp = match client.get(parsed).send().await {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("请求 {raw_url} 失败: {e}");
                continue;
            }
        };
        if !resp.status().is_success() {
            last_err = format!("镜像返回 HTTP {}: {raw_url}", resp.status());
            continue;
        }
        let expected_total = resp.content_length().unwrap_or(0);
        let mut file = match std::fs::File::create(&part_path) {
            Ok(f) => f,
            Err(e) => return Err(format!("创建临时模型文件失败: {e}")),
        };
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut last_report: u64 = 0;
        let mut stream_err: Option<String> = None;
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if let Err(e) = file.write_all(&chunk) {
                        stream_err = Some(format!("写入模型文件失败: {e}"));
                        break;
                    }
                    hasher.update(&chunk);
                    downloaded = downloaded.saturating_add(chunk.len() as u64);
                    if downloaded.saturating_sub(last_report) >= 256 * 1024 {
                        last_report = downloaded;
                        on_progress(downloaded, expected_total);
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    stream_err = Some(format!("下载中断 ({raw_url}): {e}"));
                    break;
                }
            }
        }
        if let Some(err) = stream_err {
            let _ = std::fs::remove_file(&part_path);
            last_err = err;
            continue;
        }
        if let Err(e) = file.sync_all() {
            let _ = std::fs::remove_file(&part_path);
            return Err(format!("刷新模型文件失败: {e}"));
        }
        drop(file);
        if expected_bytes > 0 && downloaded != expected_bytes {
            let _ = std::fs::remove_file(&part_path);
            last_err = format!(
                "下载文件大小不匹配（{downloaded} B != 预期 {expected_bytes} B）: {raw_url}"
            );
            continue;
        }
        if expected_bytes == 0 && downloaded < min_bytes {
            let _ = std::fs::remove_file(&part_path);
            last_err = format!(
                "下载文件过小（{downloaded} B < 最小预期 {min_bytes} B）: {raw_url}"
            );
            continue;
        }
        if expected_total > 0 && downloaded < expected_total {
            let _ = std::fs::remove_file(&part_path);
            last_err = format!(
                "下载不完整（{downloaded} B / {expected_total} B）: {raw_url}"
            );
            continue;
        }
        if !expected_sha.is_empty() {
            let digest = hex::encode(hasher.finalize());
            if !digest.eq_ignore_ascii_case(expected_sha) {
                let _ = std::fs::remove_file(&part_path);
                last_err = format!(
                    "模型文件校验失败（SHA-256 不匹配）：实际 {digest}，预期 {expected_sha} ({raw_url})"
                );
                continue;
            }
        }
        std::fs::rename(&part_path, dest).map_err(|e| {
            let _ = std::fs::remove_file(&part_path);
            format!("原子替换模型文件失败: {e}")
        })?;
        on_progress(downloaded, expected_total.max(downloaded));
        return Ok(downloaded);
    }
    Err(last_err)
}

/// Download a single model file atomically to `dest` (via `<dest>.part`), trying
/// mirror URLs in order and reporting `(file_downloaded, file_total)` progress.
pub async fn download_file_with_mirrors(
    urls: &[String],
    dest: &Path,
    min_bytes: u64,
    on_progress: impl FnMut(u64, u64),
) -> Result<u64, String> {
    download_file_verified_with_mirrors(urls, dest, min_bytes, 0, "", on_progress).await
}

/// Download all missing or corrupted files of `spec` into an isolated staging
/// directory using explicit `base_urls`, verifying exact size and SHA-256.
pub async fn download_builtin_model_to_staging_with_base_urls(
    data_dir: &Path,
    spec: &BuiltinModelSpec,
    base_urls: &[String],
    mut on_progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let target_dir = data_dir.join(spec.rel_dir);
    let mut reusable: Vec<(&BuiltinModelFile, PathBuf, u64)> = Vec::new();
    let mut to_download: Vec<&BuiltinModelFile> = Vec::new();
    let mut needed_bytes: u64 = 0;

    for f in spec.files {
        let existing = target_dir.join(f.local_name);
        if let Ok(len) = verify_spec_file(&existing, f) {
            reusable.push((f, existing, len));
        } else {
            to_download.push(f);
            needed_bytes = needed_bytes.saturating_add(if f.expected_bytes > 0 {
                f.expected_bytes
            } else {
                f.min_bytes
            });
        }
    }

    // Fail fast on low disk space before creating staging dirs or touching the network.
    check_disk_space_for_bytes(data_dir, needed_bytes)?;

    let safe_id: String = spec
        .id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let staging_dir = data_dir
        .join("models")
        .join(format!(".staging-{safe_id}-{}", &generate_uuid_v4()[..12]));
    std::fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("创建模型暂存目录失败: {e}"))?;
    let mut guard = StagingDirGuard {
        path: staging_dir.clone(),
        armed: true,
    };

    let mut completed_bytes: u64 = 0;
    for (f, existing, len) in reusable {
        let staged = staging_dir.join(f.local_name);
        copy_or_hardlink_file(&existing, &staged)?;
        completed_bytes = completed_bytes.saturating_add(len);
        on_progress(completed_bytes, spec.total_bytes.max(completed_bytes));
    }

    for f in to_download {
        let dest = staging_dir.join(f.local_name);
        let urls: Vec<String> = base_urls
            .iter()
            .map(|base| {
                format!(
                    "{}/{}/resolve/main/{}",
                    base.trim_end_matches('/'),
                    spec.hf_repo,
                    f.remote_path
                )
            })
            .collect();
        let base_done = completed_bytes;
        let total_hint = spec.total_bytes;
        let size = download_file_verified_with_mirrors(
            &urls,
            &dest,
            f.min_bytes,
            f.expected_bytes,
            f.sha256,
            |d, t| {
                let eff_total = total_hint.max(base_done.saturating_add(t));
                on_progress(base_done.saturating_add(d), eff_total);
            },
        )
        .await?;
        completed_bytes = completed_bytes.saturating_add(size);
        on_progress(completed_bytes, spec.total_bytes.max(completed_bytes));
    }

    guard.armed = false;
    Ok(staging_dir)
}

/// Download all files of a [`BuiltinModelSpec`] into an isolated staging directory
/// under `<data_dir>/models/.staging-<id>-<uuid>`, reusing already-verified files.
pub async fn download_builtin_model_to_staging(
    data_dir: &Path,
    spec: &BuiltinModelSpec,
    on_progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let mirrors = resolve_model_mirrors();
    download_builtin_model_to_staging_with_base_urls(data_dir, spec, &mirrors, on_progress).await
}

/// Re-verify every staged file and atomically promote `staging_dir` into
/// `<data_dir>/<spec.rel_dir>`, rolling back all backed-up files on any error.
pub fn promote_staged_builtin_model(
    data_dir: &Path,
    spec: &BuiltinModelSpec,
    staging_dir: &Path,
) -> Result<PathBuf, String> {
    // Re-verify all staged files before modifying the target directory.
    for f in spec.files {
        verify_spec_file(&staging_dir.join(f.local_name), f)?;
    }

    let target_dir = data_dir.join(spec.rel_dir);
    std::fs::create_dir_all(&target_dir).map_err(|e| format!("创建模型目录失败: {e}"))?;

    let mut backups: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut installed_new: Vec<PathBuf> = Vec::new();

    for f in spec.files {
        let staged = staging_dir.join(f.local_name);
        let dest = target_dir.join(f.local_name);
        if dest.exists() {
            let bak = target_dir.join(format!(
                "{}.bak.{}",
                f.local_name,
                &generate_uuid_v4()[..12]
            ));
            if let Err(e) = std::fs::rename(&dest, &bak) {
                rollback_promotion(&backups, &installed_new);
                return Err(format!("备份旧模型文件失败 ({}): {e}", dest.display()));
            }
            backups.push((dest.clone(), bak));
        } else {
            installed_new.push(dest.clone());
        }

        if let Err(e) = move_file_with_fallback(&staged, &dest) {
            rollback_promotion(&backups, &installed_new);
            return Err(e);
        }
    }

    for (_, bak) in &backups {
        let _ = std::fs::remove_file(bak);
    }
    cleanup_staging_dir(staging_dir);
    Ok(target_dir)
}

/// Download all files of a [`BuiltinModelSpec`] into an isolated staging dir,
/// verify their SHA-256 digests, and atomically promote into `<data_dir>/<spec.rel_dir>/`.
pub async fn download_builtin_model(
    data_dir: &Path,
    spec: &BuiltinModelSpec,
    on_progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let staging_dir = download_builtin_model_to_staging(data_dir, spec, on_progress).await?;
    let res = promote_staged_builtin_model(data_dir, spec, &staging_dir);
    if res.is_err() {
        cleanup_staging_dir(&staging_dir);
    }
    res
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogModelEntry {
    pub id: String,
    pub version: String,
    pub kind: String, // "asr" | "voiceprint" | "semantic"
    pub engine: String,
    pub name: String,
    pub description: String,
    pub languages: Vec<String>,
    pub platform: String,
    pub arch: String,
    pub size_bytes: u64,
    pub download_url: Option<String>,
    pub source_status: String, // "installed" | "reusable_local" | "downloadable"
    pub installed: bool,
    pub reusable: bool,
    pub recommended: bool,
    pub note: String,
}

pub fn build_model_catalog(store: &Store, lang: Option<&str>) -> Value {
    let platform = current_platform();
    let arch = current_arch();
    let lang_norm = lang.unwrap_or("zh").trim().to_ascii_lowercase();
    let is_zh = lang_norm.starts_with("zh") || lang_norm.is_empty();
    let data_dir = store.db_path.parent();

    let report = resources::list_resources(store).ok();
    let installed_packs = report
        .as_ref()
        .map(|r| r.packs.as_slice())
        .unwrap_or(&[]);
    let discovered = report
        .as_ref()
        .map(|r| r.discovered_local.as_slice())
        .unwrap_or(&[]);

    let has_active_kind = |k: &str| {
        installed_packs
            .iter()
            .any(|p| p.kind == k && p.status == "active")
    };
    let has_local_kind = |k: &str| discovered.iter().any(|d| d.kind == k && d.reusable);

    let asr_builtin_ready = data_dir
        .is_some_and(|d| verify_builtin_model_integrity(d, &BUILTIN_ASR_SPEC).is_ok());
    let vp_builtin_ready = data_dir
        .is_some_and(|d| verify_builtin_model_integrity(d, &BUILTIN_VOICEPRINT_SPEC).is_ok());
    let sem_builtin_ready = data_dir
        .is_some_and(|d| verify_builtin_model_integrity(d, &BUILTIN_SEMANTIC_SPEC).is_ok());

    let asr_installed = has_active_kind("asr") || has_active_kind("sherpa") || asr_builtin_ready;
    let asr_reusable = !asr_installed && has_local_kind("asr");
    let vp_installed = has_active_kind("voiceprint") || vp_builtin_ready;
    let vp_reusable = !vp_installed && has_local_kind("voiceprint");
    let sem_installed =
        has_active_kind("semantic") || has_active_kind("embedding") || sem_builtin_ready;
    let sem_reusable = !sem_installed && (has_local_kind("semantic") || has_local_kind("embedding"));

    let asr_default_url = crate::env_var_compat(
        "MEMOBATON_CATALOG_ASR_URL",
        "MEMOPHIN_CATALOG_ASR_URL",
    )
    .or_else(|| builtin_model_urls(&BUILTIN_ASR_SPEC, "model.int8.onnx").into_iter().next());
    let vp_default_url = crate::env_var_compat(
        "MEMOBATON_CATALOG_VOICEPRINT_URL",
        "MEMOPHIN_CATALOG_VOICEPRINT_URL",
    )
    .or_else(|| {
        builtin_model_urls(
            &BUILTIN_VOICEPRINT_SPEC,
            "3dspeaker_speech_campplus_sv_zh_en_16k-common_advanced.onnx",
        )
        .into_iter()
        .next()
    });
    let sem_default_url = crate::env_var_compat(
        "MEMOBATON_CATALOG_SEMANTIC_URL",
        "MEMOPHIN_CATALOG_SEMANTIC_URL",
    )
    .or_else(|| {
        builtin_model_urls(&BUILTIN_SEMANTIC_SPEC, "onnx/model_quantized.onnx")
            .into_iter()
            .next()
    });

    let mut entries = vec![
        CatalogModelEntry {
            id: BUILTIN_ASR_MODEL_ID.to_string(),
            version: "2024-07-17".to_string(),
            kind: "asr".to_string(),
            engine: "sherpa-onnx".to_string(),
            name: "SenseVoice Small INT8 (多语言离线转写)".to_string(),
            description: "推荐的本地离线语音转写模型，支持中/英/日/韩/粤语，INT8 量化约 228 MB。".to_string(),
            languages: vec!["zh".into(), "en".into(), "ja".into(), "ko".into(), "yue".into()],
            platform: "any".to_string(),
            arch: "any".to_string(),
            size_bytes: BUILTIN_ASR_SPEC.total_bytes,
            download_url: asr_default_url,
            source_status: if asr_installed {
                "installed"
            } else if asr_reusable {
                "reusable_local"
            } else {
                "downloadable"
            }
            .to_string(),
            installed: asr_installed,
            reusable: asr_reusable,
            recommended: true,
            note: if asr_installed {
                "已安装并激活，可直接转写".to_string()
            } else if asr_reusable {
                "检测到宿主已有兼容本地模型，可直接复用".to_string()
            } else {
                "开启录音时将自动从镜像源后台下载并激活（hf-mirror.com 优先，回退 huggingface.co）".to_string()
            },
        },
        CatalogModelEntry {
            id: BUILTIN_VOICEPRINT_MODEL_ID.to_string(),
            version: "1.0.0".to_string(),
            kind: "voiceprint".to_string(),
            engine: "sherpa-onnx".to_string(),
            name: "3D-Speaker CAM++ (本地声纹识别)".to_string(),
            description: "离线说话人声纹特征提取模型，约 28 MB，随包内置 libsherpa-onnx-c-api 运行。".to_string(),
            languages: vec!["zh".into(), "en".into(), "multi".into()],
            platform: "any".to_string(),
            arch: "any".to_string(),
            size_bytes: BUILTIN_VOICEPRINT_SPEC.total_bytes,
            download_url: vp_default_url,
            source_status: if vp_installed {
                "installed"
            } else if vp_reusable {
                "reusable_local"
            } else {
                "downloadable"
            }
            .to_string(),
            installed: vp_installed,
            reusable: vp_reusable,
            recommended: true,
            note: if vp_installed {
                "已安装并激活".to_string()
            } else if vp_reusable {
                "检测到宿主已有兼容声纹模型".to_string()
            } else {
                "开启录音时将自动从镜像源后台下载并激活".to_string()
            },
        },
        CatalogModelEntry {
            id: BUILTIN_SEMANTIC_MODEL_ID.to_string(),
            version: "1.5.0".to_string(),
            kind: "semantic".to_string(),
            engine: "local-onnx".to_string(),
            name: "BGE-small-zh-v1.5 INT8 (内置本机语义向量)".to_string(),
            description: "无需 Ollama 或云端！约 24 MB，由随包内置的 libonnxruntime 直接在本机计算中英双语向量并建立混合检索索引。".to_string(),
            languages: vec!["zh".into(), "en".into()],
            platform: "any".to_string(),
            arch: "any".to_string(),
            size_bytes: BUILTIN_SEMANTIC_SPEC.total_bytes,
            download_url: sem_default_url,
            source_status: if sem_installed {
                "installed"
            } else if sem_reusable {
                "reusable_local"
            } else {
                "downloadable"
            }
            .to_string(),
            installed: sem_installed,
            reusable: sem_reusable,
            recommended: true,
            note: if sem_installed {
                "已安装本地语义向量模型，可直接混合检索".to_string()
            } else if sem_reusable {
                "检测到本地向量模型，可直接复用".to_string()
            } else {
                "默认开启语义检索时自动从镜像源后台下载（约 24 MB）；未就绪期间关键词与原文检索照常可用".to_string()
            },
        },
    ];

    if !is_zh {
        entries[0].note = if asr_installed {
            "Installed and active.".to_string()
        } else if asr_reusable {
            "Compatible local ASR model discovered.".to_string()
        } else {
            "Automatically downloads in the background when recording is enabled.".to_string()
        };
    }

    let segmentation = &BUILTIN_SEGMENTATION_SPEC;
    let installed = data_dir.as_deref().is_some_and(|dir| verify_builtin_model_integrity(dir,segmentation).is_ok());
    entries.push(CatalogModelEntry {
        id: segmentation.id.to_string(),version:"3.0".to_string(),kind:"segmentation".to_string(),
        engine:"sherpa-onnx".to_string(), name:"Pyannote 3.0（说话人分离）".to_string(),
        description:"按发言切分并对齐词级时间，配合本地声纹模型使用。".to_string(),
        languages:vec!["multi".into()],platform:"any".into(),arch:"any".into(),size_bytes:segmentation.total_bytes,
        download_url:builtin_model_urls(segmentation,"model.onnx").into_iter().next(),
        source_status:if installed {"installed"} else {"downloadable"}.into(), installed,reusable:false,recommended:true,
        note:"未就绪时由声纹模型按窗口区分说话人。".into()
    });
    json!({
        "platform": platform,
        "arch": arch,
        "language": if lang_norm.is_empty() { "zh" } else { &lang_norm },
        "free_bytes": resources::available_disk_bytes(&resources::resources_root(store)),
        "models": entries,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceJob {
    pub id: String,
    pub feature: String,
    pub resource_id: String,
    pub status: String, // "queued" | "running" | "succeeded" | "failed" | "skipped" | "needs_config"
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub message: String,
    pub error: Option<String>,
    pub updated_at: String,
}

#[derive(Default)]
pub struct ResourceJobRegistry {
    jobs: Mutex<BTreeMap<String, ResourceJob>>,
}

impl ResourceJobRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn find_active_by_resource(&self, resource_id: &str) -> Option<ResourceJob> {
        let map = self.jobs.lock().unwrap();
        map.values()
            .find(|j| {
                j.resource_id == resource_id && (j.status == "queued" || j.status == "running")
            })
            .cloned()
    }

    /// Check and reserve under one lock. Only the creator starts a download.
    pub fn queue_once(
        &self,
        feature: &str,
        resource_id: &str,
        total_bytes: u64,
        message: &str,
    ) -> (ResourceJob, bool) {
        let mut jobs = self.jobs.lock().unwrap();
        if let Some(active) = jobs.values().find(|j| {
            j.resource_id == resource_id && matches!(j.status.as_str(), "queued" | "running")
        }) {
            return (active.clone(), false);
        }
        let job = Self::new_job(feature, resource_id, "queued", total_bytes, message);
        jobs.insert(job.id.clone(), job.clone());
        (job, true)
    }

    pub fn create(&self, feature: &str, resource_id: &str, status: &str, total_bytes: u64, message: &str) -> ResourceJob {
        let job = Self::new_job(feature, resource_id, status, total_bytes, message);
        self.jobs.lock().unwrap().insert(job.id.clone(), job.clone());
        job
    }

    fn new_job(feature: &str, resource_id: &str, status: &str, total_bytes: u64, message: &str) -> ResourceJob {
        let id = format!("job_{}", &generate_uuid_v4()[..12]);
        ResourceJob {
            id,
            feature: feature.to_string(),
            resource_id: resource_id.to_string(),
            status: status.to_string(),
            downloaded_bytes: 0,
            total_bytes,
            message: message.to_string(),
            error: None,
            updated_at: to_iso(Utc::now()),
        }
    }

    pub fn update(
        &self,
        id: &str,
        status: &str,
        downloaded_bytes: u64,
        total_bytes: u64,
        message: &str,
        error: Option<String>,
    ) {
        let mut map = self.jobs.lock().unwrap();
        if let Some(j) = map.get_mut(id) {
            j.status = status.to_string();
            j.downloaded_bytes = downloaded_bytes;
            if total_bytes > 0 {
                j.total_bytes = total_bytes;
            }
            j.message = message.to_string();
            j.error = error;
            j.updated_at = to_iso(Utc::now());
        }
    }

    pub fn list(&self) -> Vec<ResourceJob> {
        let mut out: Vec<ResourceJob> = self.jobs.lock().unwrap().values().cloned().collect();
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));
        out
    }

    pub fn get(&self, id: &str) -> Option<ResourceJob> {
        self.jobs.lock().unwrap().get(id).cloned()
    }
}

pub type SharedJobRegistry = Arc<ResourceJobRegistry>;

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn simultaneous_requests_share_one_resource_job_and_failure_allows_retry() {
        let jobs = ResourceJobRegistry::new();
        let request = || jobs.queue_once("recording", "local", 42, "");
        let (first, created) = request();
        assert!(created);
        for state in ["queued", "running"] {
            jobs.update(&first.id, state, 0, 42, "", None);
            let (existing, created) = request();
            assert!(!created);
            assert_eq!(first.id, existing.id);
        }
        jobs.update(&first.id, "failed", 0, 42, "", None);
        let (retry, created) = request();
        assert!(created);
        assert_ne!(first.id, retry.id);
    }

    fn sha256_hex_bytes(data: &[u8]) -> String {
        hex::encode(Sha256::digest(data))
    }

    fn temp_test_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "memobaton-guided-{label}-{}",
            &generate_uuid_v4()[..12]
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn spawn_mock_http_server(
        routes: HashMap<String, Vec<u8>>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let routes = routes.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = match sock.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    if let Some(body) = routes.get(path) {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(header.as_bytes()).await;
                        let _ = sock.write_all(body).await;
                    } else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                    let _ = sock.shutdown().await;
                });
            }
        });
        (base_url, handle)
    }

    #[tokio::test]
    async fn same_size_corrupted_file_is_rejected_and_replaced_via_staging() {
        let valid_a = b"valid-model-alpha-payload-0123456789".to_vec();
        let valid_b = b"valid-model-beta-payload-abcdefghij!".to_vec();
        assert_eq!(valid_a.len(), valid_b.len());
        let corrupt_a = vec![b'X'; valid_a.len()];

        let sha_a: &'static str = Box::leak(sha256_hex_bytes(&valid_a).into_boxed_str());
        let sha_b: &'static str = Box::leak(sha256_hex_bytes(&valid_b).into_boxed_str());
        let files: &'static [BuiltinModelFile] = Box::leak(Box::new([
            BuiltinModelFile {
                remote_path: "alpha.bin",
                local_name: "alpha.bin",
                min_bytes: 1,
                expected_bytes: valid_a.len() as u64,
                sha256: sha_a,
            },
            BuiltinModelFile {
                remote_path: "beta.bin",
                local_name: "beta.bin",
                min_bytes: 1,
                expected_bytes: valid_b.len() as u64,
                sha256: sha_b,
            },
        ]));
        let spec = BuiltinModelSpec {
            id: "test.corrupt-replace",
            hf_repo: "test/repo",
            rel_dir: "models/test/corrupt-replace",
            total_bytes: (valid_a.len() + valid_b.len()) as u64,
            files,
        };

        let data_dir = temp_test_dir("corrupt-replace");
        let target_dir = data_dir.join(spec.rel_dir);
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::write(target_dir.join("alpha.bin"), &corrupt_a).unwrap();
        std::fs::write(target_dir.join("beta.bin"), &valid_b).unwrap();

        let err = verify_builtin_model_integrity(&data_dir, &spec).unwrap_err();
        assert!(err.contains("SHA-256"), "unexpected error: {err}");

        let mut routes = HashMap::new();
        routes.insert(
            "/test/repo/resolve/main/alpha.bin".to_string(),
            valid_a.clone(),
        );
        // Deliberately do NOT serve beta.bin so the test proves beta.bin was reused.
        let (base_url, handle) = spawn_mock_http_server(routes).await;

        let staging_dir = download_builtin_model_to_staging_with_base_urls(
            &data_dir,
            &spec,
            &[base_url],
            |_, _| {},
        )
        .await
        .expect("staging download should replace corrupt alpha and reuse valid beta");

        // Target directory must still have the old corrupted file until promote runs.
        assert_eq!(
            std::fs::read(target_dir.join("alpha.bin")).unwrap(),
            corrupt_a
        );

        let promoted = promote_staged_builtin_model(&data_dir, &spec, &staging_dir)
            .expect("promotion should succeed");
        assert_eq!(promoted, target_dir);
        assert!(!staging_dir.exists(), "staging dir should be cleaned up");
        assert_eq!(
            std::fs::read(target_dir.join("alpha.bin")).unwrap(),
            valid_a
        );
        assert_eq!(
            std::fs::read(target_dir.join("beta.bin")).unwrap(),
            valid_b
        );
        assert!(verify_builtin_model_integrity(&data_dir, &spec).is_ok());

        handle.abort();
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[tokio::test]
    async fn corrupted_same_size_download_is_rejected_and_preserves_existing_file() {
        let valid_a = b"original-good-model-bytes-0123456789".to_vec();
        let bad_a = vec![b'Z'; valid_a.len()];
        assert_eq!(bad_a.len(), valid_a.len());

        let sha_a: &'static str = Box::leak(sha256_hex_bytes(&valid_a).into_boxed_str());
        let files: &'static [BuiltinModelFile] = Box::leak(Box::new([BuiltinModelFile {
            remote_path: "alpha.bin",
            local_name: "alpha.bin",
            min_bytes: 1,
            expected_bytes: valid_a.len() as u64,
            sha256: sha_a,
        }]));
        let spec = BuiltinModelSpec {
            id: "test.bad-mirror",
            hf_repo: "test/bad",
            rel_dir: "models/test/bad-mirror",
            total_bytes: valid_a.len() as u64,
            files,
        };

        let data_dir = temp_test_dir("bad-mirror");
        let target_dir = data_dir.join(spec.rel_dir);
        std::fs::create_dir_all(&target_dir).unwrap();
        let target_file = target_dir.join("alpha.bin");
        std::fs::write(&target_file, &valid_a).unwrap();

        let mut routes = HashMap::new();
        routes.insert("/test/bad/resolve/main/alpha.bin".to_string(), bad_a);
        let (base_url, handle) = spawn_mock_http_server(routes).await;

        let err = download_file_verified_with_mirrors(
            &[format!("{base_url}/test/bad/resolve/main/alpha.bin")],
            &data_dir.join("models/staging/alpha.bin"),
            1,
            valid_a.len() as u64,
            sha_a,
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(err.contains("SHA-256"), "unexpected error: {err}");
        assert!(
            !data_dir.join("models/staging/alpha.bin").exists(),
            "corrupt download must not be renamed into place"
        );
        assert_eq!(
            std::fs::read(&target_file).unwrap(),
            valid_a,
            "existing valid file must remain untouched"
        );

        // Also ensure staging download rejects corrupt bytes for a missing target.
        let missing_data_dir = temp_test_dir("bad-mirror-missing");
        let err2 = download_builtin_model_to_staging_with_base_urls(
            &missing_data_dir,
            &spec,
            &[base_url],
            |_, _| {},
        )
        .await
        .unwrap_err();
        assert!(err2.contains("SHA-256"), "unexpected error: {err2}");
        assert!(
            !missing_data_dir.join(spec.rel_dir).exists(),
            "target dir must not be created on failed staged download"
        );

        handle.abort();
        let _ = std::fs::remove_dir_all(&data_dir);
        let _ = std::fs::remove_dir_all(&missing_data_dir);
    }

    #[test]
    fn low_disk_space_guard_fails_before_touching_target_or_network() {
        let valid_a = b"tiny-model-payload".to_vec();
        let sha_a: &'static str = Box::leak(sha256_hex_bytes(&valid_a).into_boxed_str());
        let files: &'static [BuiltinModelFile] = Box::leak(Box::new([BuiltinModelFile {
            remote_path: "alpha.bin",
            local_name: "alpha.bin",
            min_bytes: 1,
            expected_bytes: valid_a.len() as u64,
            sha256: sha_a,
        }]));
        let spec = BuiltinModelSpec {
            id: "test.low-space",
            hf_repo: "test/space",
            rel_dir: "models/test/low-space",
            total_bytes: valid_a.len() as u64,
            files,
        };

        // Direct deterministic helper checks.
        let err_direct =
            check_disk_space_with_available(Some(DISK_SPACE_SAFETY_MARGIN_BYTES), 1).unwrap_err();
        assert!(err_direct.contains("磁盘空间不足"), "unexpected error: {err_direct}");
        assert!(
            check_disk_space_with_available(Some(DISK_SPACE_SAFETY_MARGIN_BYTES + 1024), 1024)
                .is_ok()
        );

        // Env override path exercised through download_builtin_model_to_staging_with_base_urls.
        let data_dir = temp_test_dir("low-space");
        let target_dir = data_dir.join(spec.rel_dir);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let res = {
            let _guard = ENV_LOCK.lock().unwrap();
            std::env::set_var("MEMOBATON_TEST_FORCE_FREE_BYTES", "1024");
            let r = rt.block_on(download_builtin_model_to_staging_with_base_urls(
                &data_dir,
                &spec,
                &["http://127.0.0.1:1".to_string()],
                |_, _| {},
            ));
            std::env::remove_var("MEMOBATON_TEST_FORCE_FREE_BYTES");
            r
        };
        let err = res.unwrap_err();
        assert!(err.contains("磁盘空间不足"), "unexpected error: {err}");
        assert!(!target_dir.exists(), "target dir must not be created");
        assert!(
            !data_dir.join("models").exists(),
            "staging dir must not be created when disk space is insufficient"
        );

        let _ = std::fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn promote_reverification_failure_leaves_existing_target_untouched() {
        let valid_a = b"stable-existing-model-bytes-123456".to_vec();
        let corrupt_a = vec![b'C'; valid_a.len()];
        let sha_a: &'static str = Box::leak(sha256_hex_bytes(&valid_a).into_boxed_str());
        let files: &'static [BuiltinModelFile] = Box::leak(Box::new([BuiltinModelFile {
            remote_path: "alpha.bin",
            local_name: "alpha.bin",
            min_bytes: 1,
            expected_bytes: valid_a.len() as u64,
            sha256: sha_a,
        }]));
        let spec = BuiltinModelSpec {
            id: "test.promote-reverify",
            hf_repo: "test/reverify",
            rel_dir: "models/test/promote-reverify",
            total_bytes: valid_a.len() as u64,
            files,
        };

        let data_dir = temp_test_dir("promote-reverify");
        let target_dir = data_dir.join(spec.rel_dir);
        let staging_dir = data_dir.join("models/.staging-test");
        std::fs::create_dir_all(&target_dir).unwrap();
        std::fs::create_dir_all(&staging_dir).unwrap();
        std::fs::write(target_dir.join("alpha.bin"), &valid_a).unwrap();
        std::fs::write(staging_dir.join("alpha.bin"), &corrupt_a).unwrap();

        let err = promote_staged_builtin_model(&data_dir, &spec, &staging_dir).unwrap_err();
        assert!(err.contains("SHA-256"), "unexpected error: {err}");
        assert_eq!(std::fs::read(target_dir.join("alpha.bin")).unwrap(), valid_a);

        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
