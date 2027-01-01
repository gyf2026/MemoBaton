//! Organization and supplemental guidance rules stored in `app_kv` with optimistic versioning.
//!
//! Persisted keys:
//! - `rules.config.v1`: current [`StoredRules`] JSON document (versioned).
//! - `rules.history.v1`: bounded list of recent [`RulesRevision`] snapshots (newest first).
//!
//! Security boundary: rules only tune prompt/summarization text and optional supplemental
//! MCP guidance. They NEVER expand token scopes, source filters, or execution authority.

use crate::rule_package::{RulePackage, BUILTIN};
use crate::store::{to_iso, Store, StoreError};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Mutex;

pub const KV_RULES_CONFIG: &str = "rules.config.v1";
pub const KV_RULES_HISTORY: &str = "rules.history.v1";

pub const MAX_RULE_BYTES: usize = 16 * 1024;
pub const MAX_HISTORY_REVISIONS: usize = 20;
pub const MAX_ACTOR_CHARS: usize = 128;
pub const MAX_REASON_CHARS: usize = 512;

pub const VALID_RULE_KEYS: &[&str] = &["project_organize", "voice_summarize", "mcp_guidance"];

pub const PERMISSIONS_BOUNDARY_NOTE: &str =
    "Rules only configure organizer prompts and optional supplemental guidance; they never expand token permissions, source access, or execution authority.";

/// D6 raw-dialogue-first project organizer rule.
/// Never requires Agent-authored summaries, items, or topic keys.
const LEGACY_PROJECT: &str = "\
你是 MemoBaton 的项目对话整理助手。请仅根据已授权保存的用户原文与 Agent 公开回复，整理当前项目的可回溯摘要。
输出 JSON 字段：summary、overview、progress、decisions、handoff_context。

核心原则（D6 原文优先）：
1. 只依据材料中的用户原文和面向用户的 Agent 公开回复，不要求 Agent 预先撰写接手摘要、items 或 topic_key；缺少可选字段或思考过程属于正常现象，不得编造或追讨。
2. 明确区分：用户原话要求/纠正、Agent 公开回复、实际已验证进展、待办与推测。Agent 建议未经用户明确同意不得写成决定（decisions）；历史单次授权不延续为新授权。
3. 同一项目、主题和适用条件下，以发生时间（occurred_at）较晚的用户明确表达为准，仅替换冲突条件，兼容要求并存。补报时间、整理时间、转述或另一 Agent 的回复不能覆盖用户明确约束。先后不明时保留分歧并标注待核对。
4. 忽略无实质变化的保活探测、重复重试、纯寒暄和思考过程。不得记录密钥、口令、令牌或用户要求不记的内容。
5. 使用材料主要语言，本人用「我」指代。摘要是可重建视图，不能替代原文、扩大可见范围或覆盖人工备注（manual_notes）。";

/// Voice transcript summarization rule (ported from Locket `memory_rules.json`).
const LEGACY_VOICE: &str = "\
使用材料中的主要语言，仅保留有依据的内容。归纳主要活动、决定、待办和时间点，区分「我」和其他人的陈述。
1. 当识别到本人声纹（说话人标注为「我」）或涉及本人活动、发言、决定、待办时，统一用「我」表示，不要用「用户」或「用户本人」指代。
2. 若仅有「我」的语音且明显不是在与他人现场交谈（如语音输入、给他人发消息或对 AI 下指令），不要误生成待办或决定，仅在摘要中简短标注「推测我当时在做……」。
3. 同一时间段的不同录音来源，只有明确属于同一场对话或场景时才合并；否则按场景分开整理。
4. 同一事项的重复表达合并，保留变化条件、最终结果与未解决分歧。请求、尝试、完成和本人验收分开表述。
5. 转写校对仅限影响理解或检索的关键专有名词（人名、项目名、产品名、地名、专业术语）。不整理声纹采样、无实质内容或单独的寒暄。";

pub const DEFAULT_MCP_GUIDANCE_ZH: &str = "";
pub const DEFAULT_MCP_GUIDANCE_EN: &str = "";

static RULES_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuleKey {
    ProjectOrganize,
    VoiceSummarize,
    McpGuidance,
}

impl RuleKey {
    pub fn as_str(self) -> &'static str {
        match self {
            RuleKey::ProjectOrganize => "project_organize",
            RuleKey::VoiceSummarize => "voice_summarize",
            RuleKey::McpGuidance => "mcp_guidance",
        }
    }
}

pub fn validate_rule_key(key: &str) -> Result<RuleKey, RulesError> {
    match key.trim() {
        "project_organize" => Ok(RuleKey::ProjectOrganize),
        "voice_summarize" => Ok(RuleKey::VoiceSummarize),
        "mcp_guidance" => Ok(RuleKey::McpGuidance),
        "" => Err(RulesError::Validation("rule key must not be empty".into())),
        other => Err(RulesError::Validation(format!(
            "unknown rule key '{}' (allowed: {})",
            other,
            VALID_RULE_KEYS.join(", ")
        ))),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct McpGuidance {
    #[serde(default)]
    pub zh: String,
    #[serde(default)]
    pub en: String,
}

impl Default for McpGuidance {
    fn default() -> Self {
        Self {
            zh: DEFAULT_MCP_GUIDANCE_ZH.to_string(),
            en: DEFAULT_MCP_GUIDANCE_EN.to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RulesBundle {
    pub package: RulePackage,
    pub previous_edition: Option<u32>,
    pub builtin_edition: u32,
    pub version: u64,
    pub project_organize: String,
    pub voice_summarize: String,
    pub mcp_guidance: McpGuidance,
    pub customized_keys: Vec<String>,
    pub digest: String,
    pub updated_at: Option<String>,
    pub updated_by: Option<String>,
    pub permissions_note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RulesPatch {
    #[serde(default)]
    pub project_organize: Option<String>,
    #[serde(default)]
    pub voice_summarize: Option<String>,
    #[serde(default)]
    pub mcp_guidance: Option<McpGuidance>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RulesRevision {
    pub version: u64,
    pub updated_at: String,
    pub actor: String,
    pub reason: String,
    pub changed_keys: Vec<String>,
    pub digest: String,
    pub project_organize: String,
    pub voice_summarize: String,
    pub mcp_guidance: McpGuidance,
}

#[derive(Debug, Clone)]
pub enum RulesError {
    Conflict { expected: u64, current: u64 },
    Validation(String),
    Store(StoreError),
}

impl std::fmt::Display for RulesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RulesError::Conflict { expected, current } => write!(
                f,
                "rules version conflict: expected {expected}, current is {current}"
            ),
            RulesError::Validation(msg) => write!(f, "rules validation error: {msg}"),
            RulesError::Store(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for RulesError {}

impl From<StoreError> for RulesError {
    fn from(value: StoreError) -> Self {
        RulesError::Store(value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRules {
    #[serde(default)]
    package: Option<RulePackage>,
    #[serde(default)]
    previous: Option<RulePackage>,
    #[serde(default)]
    project_custom: bool,
    #[serde(default)]
    voice_custom: bool,
    version: u64,
    project_organize: String,
    voice_summarize: String,
    mcp_guidance: McpGuidance,
    updated_at: Option<String>,
    updated_by: Option<String>,
}

impl StoredRules {
    fn defaults() -> Self {
        Self {
            version: 0,
            package: Some(BUILTIN.clone()),
            previous: None,
            project_custom: false,
            voice_custom: false,
            project_organize: BUILTIN.project_organize.to_string(),
            voice_summarize: BUILTIN.voice_summarize.to_string(),
            mcp_guidance: McpGuidance::default(),
            updated_at: None,
            updated_by: None,
        }
    }

    fn into_bundle(self) -> RulesBundle {
        let package = self.package.unwrap_or_else(|| BUILTIN.clone());
        let mut customized_keys = Vec::new();
        if self.project_custom {
            customized_keys.push("project_organize".to_string());
        }
        if self.voice_custom {
            customized_keys.push("voice_summarize".to_string());
        }
        if self.mcp_guidance != McpGuidance::default() {
            customized_keys.push("mcp_guidance".to_string());
        }
        let digest = rules_digest(
            &package,
            &self.project_organize,
            &self.voice_summarize,
            &self.mcp_guidance,
        );
        RulesBundle {
            package,
            previous_edition: self.previous.map(|p| p.edition),
            builtin_edition: BUILTIN.edition,
            version: self.version,
            project_organize: self.project_organize,
            voice_summarize: self.voice_summarize,
            mcp_guidance: self.mcp_guidance,
            customized_keys,
            digest,
            updated_at: self.updated_at,
            updated_by: self.updated_by,
            permissions_note: PERMISSIONS_BOUNDARY_NOTE.to_string(),
        }
    }
}

/// Built-in default rules bundle (version 0).
pub fn default_rules_bundle() -> RulesBundle {
    StoredRules::defaults().into_bundle()
}

/// Deterministic 16-hex-char SHA-256 digest of the canonical rule contents.
fn rules_digest(
    package: &RulePackage,
    project_organize: &str,
    voice_summarize: &str,
    mcp_guidance: &McpGuidance,
) -> String {
    let canonical = serde_json::json!({
        "package":package,
        "project_organize": project_organize,
        "voice_summarize": voice_summarize,
        "mcp_guidance": {
            "zh": mcp_guidance.zh,
            "en": mcp_guidance.en,
        },
    });
    let bytes = serde_json::to_vec(&canonical).expect("serializing canonical rules");
    let hash = Sha256::digest(bytes);
    hex::encode(&hash[..8])
}

/// Read the active rules bundle (returns built-in defaults at version 0 when unset).
pub fn get_rules(store: &Store) -> Result<RulesBundle, StoreError> {
    let stored = load_stored_rules(store)?;
    Ok(stored.into_bundle())
}

/// Look up a fixed template in this center only. Missing text uses the caller's fallback.
pub fn guidance(store: &Store, key: &str) -> Option<String> {
    let stored = load_stored_rules(store).ok()?;
    stored.package.as_ref().unwrap_or(&BUILTIN).guidance(key).map(str::to_owned)
}

/// Update one or more built-in rule sets using optimistic versioning.
pub fn update_rules(
    store: &Store,
    expected_version: u64,
    patch: RulesPatch,
    actor: &str,
    reason: &str,
) -> Result<RulesBundle, RulesError> {
    if store.read_only {
        return Err(RulesError::Store(StoreError::ReadOnly));
    }
    if patch.project_organize.is_none()
        && patch.voice_summarize.is_none()
        && patch.mcp_guidance.is_none()
    {
        return Err(RulesError::Validation(
            "patch must include at least one rule field".into(),
        ));
    }

    let actor_clean = clean_metadata(actor, MAX_ACTOR_CHARS, "unknown");
    let reason_clean = clean_metadata(reason, MAX_REASON_CHARS, "update");

    let _guard = RULES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut current = load_stored_rules(store)?;
    if current.version != expected_version {
        return Err(RulesError::Conflict {
            expected: expected_version,
            current: current.version,
        });
    }

    let mut changed_keys = Vec::new();
    if let Some(raw) = patch.project_organize {
        let cleaned = validate_required_rule("project_organize", &raw)?;
        if cleaned != current.project_organize {
            current.project_custom = cleaned
                != current
                    .package
                    .as_ref()
                    .unwrap_or(&BUILTIN)
                    .project_organize;
            current.project_organize = cleaned;
        }
        changed_keys.push("project_organize".to_string());
    }
    if let Some(raw) = patch.voice_summarize {
        let cleaned = validate_required_rule("voice_summarize", &raw)?;
        if cleaned != current.voice_summarize {
            current.voice_custom =
                cleaned != current.package.as_ref().unwrap_or(&BUILTIN).voice_summarize;
            current.voice_summarize = cleaned;
        }
        changed_keys.push("voice_summarize".to_string());
    }
    if let Some(guidance) = patch.mcp_guidance {
        let cleaned = McpGuidance {
            zh: validate_optional_rule("mcp_guidance.zh", &guidance.zh)?,
            en: validate_optional_rule("mcp_guidance.en", &guidance.en)?,
        };
        current.mcp_guidance = cleaned;
        changed_keys.push("mcp_guidance".to_string());
    }

    persist_transition(store, current, changed_keys, actor_clean, reason_clean)
}

/// Reset either a single rule key or all built-in rules to defaults with optimistic versioning.
pub fn reset_rules(
    store: &Store,
    expected_version: u64,
    key: Option<&str>,
    actor: &str,
) -> Result<RulesBundle, RulesError> {
    if store.read_only {
        return Err(RulesError::Store(StoreError::ReadOnly));
    }
    let target = match key {
        Some(raw) => Some(validate_rule_key(raw)?),
        None => None,
    };
    let actor_clean = clean_metadata(actor, MAX_ACTOR_CHARS, "unknown");

    let _guard = RULES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut current = load_stored_rules(store)?;
    if current.version != expected_version {
        return Err(RulesError::Conflict {
            expected: expected_version,
            current: current.version,
        });
    }

    let active = current.package.as_ref().unwrap_or(&BUILTIN);
    let (changed_keys, reason) = match target {
        None => {
            current.project_custom = false;
            current.project_organize = active.project_organize.to_string();
            current.voice_custom = false;
            current.voice_summarize = active.voice_summarize.to_string();
            current.mcp_guidance = McpGuidance::default();
            (
                VALID_RULE_KEYS.iter().map(|s| (*s).to_string()).collect(),
                "reset:all".to_string(),
            )
        }
        Some(RuleKey::ProjectOrganize) => {
            current.project_custom = false;
            current.project_organize = active.project_organize.to_string();
            (
                vec!["project_organize".to_string()],
                "reset:project_organize".to_string(),
            )
        }
        Some(RuleKey::VoiceSummarize) => {
            current.voice_custom = false;
            current.voice_summarize = active.voice_summarize.to_string();
            (
                vec!["voice_summarize".to_string()],
                "reset:voice_summarize".to_string(),
            )
        }
        Some(RuleKey::McpGuidance) => {
            current.mcp_guidance = McpGuidance::default();
            (
                vec!["mcp_guidance".to_string()],
                "reset:mcp_guidance".to_string(),
            )
        }
    };

    persist_transition(store, current, changed_keys, actor_clean, reason)
}

impl RulesBundle {
    pub fn project_prompt(&self, local: bool) -> String {
        let p = &self.package;
        let mut parts = vec![
            self.project_organize.as_str(),
            &p.profile,
            &p.recent_focus,
            &p.commitments,
        ];
        if local {
            parts.push(&p.local_project);
        }
        parts.join("\n")
    }
    pub fn voice_prompt(&self, local: bool) -> String {
        let p = &self.package;
        let mut parts = vec![self.voice_summarize.as_str(), &p.commitments];
        if local {
            parts.push(&p.local_voice);
        }
        parts.join("\n")
    }
}

pub enum PackageChange {
    Install(RulePackage),
    Previous,
    Builtin,
}

pub fn change_package(
    store: &Store,
    expected_version: u64,
    change: PackageChange,
    actor: &str,
) -> Result<RulesBundle, RulesError> {
    if store.read_only {
        return Err(StoreError::ReadOnly.into());
    }
    let _guard = RULES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut current = load_stored_rules(store)?;
    if current.version != expected_version {
        return Err(RulesError::Conflict {
            expected: expected_version,
            current: current.version,
        });
    }
    let active = current.package.take().unwrap_or_else(|| BUILTIN.clone());
    let next = match change {
        PackageChange::Install(p) => {
            if p.edition <= active.edition {
                return Err(RulesError::Validation("请使用更新版本的规则包".into()));
            }
            p
        }
        PackageChange::Previous => current
            .previous
            .take()
            .ok_or_else(|| RulesError::Validation("没有可回退的规则包".into()))?,
        PackageChange::Builtin => BUILTIN.clone(),
    };
    next.validate()?;
    if next == active {
        return Err(RulesError::Validation("该规则包已生效".into()));
    }
    let mut keys = vec!["package".to_owned()];
    if !current.project_custom && active.project_organize != next.project_organize {
        current.project_organize = next.project_organize.clone();
        keys.push("project_organize".into());
    }
    if !current.voice_custom && active.voice_summarize != next.voice_summarize {
        current.voice_summarize = next.voice_summarize.clone();
        keys.push("voice_summarize".into());
    }
    let reason = format!("整理规则包 v{} → v{}", active.edition, next.edition);
    current.previous = Some(active);
    current.package = Some(next);
    persist_transition(
        store,
        current,
        keys,
        clean_metadata(actor, MAX_ACTOR_CHARS, "unknown"),
        reason,
    )
}

/// List recent rule revisions (newest first, capped at `MAX_HISTORY_REVISIONS`).
pub fn list_rules_history(store: &Store, limit: usize) -> Result<Vec<RulesRevision>, StoreError> {
    let cap = limit.min(MAX_HISTORY_REVISIONS);
    if cap == 0 {
        return Ok(Vec::new());
    }
    let mut history = load_history(store)?;
    history.truncate(cap);
    Ok(history)
}

fn persist_transition(
    store: &Store,
    mut next: StoredRules,
    changed_keys: Vec<String>,
    actor: String,
    reason: String,
) -> Result<RulesBundle, RulesError> {
    let now = to_iso(Utc::now());
    let next_version = next
        .version
        .checked_add(1)
        .ok_or_else(|| RulesError::Validation("rules version overflow".into()))?;
    next.version = next_version;
    next.updated_at = Some(now.clone());
    next.updated_by = Some(actor.clone());

    let digest = rules_digest(
        next.package.as_ref().unwrap_or(&BUILTIN),
        &next.project_organize,
        &next.voice_summarize,
        &next.mcp_guidance,
    );
    let revision = RulesRevision {
        version: next_version,
        updated_at: now,
        actor,
        reason,
        changed_keys,
        digest,
        project_organize: next.project_organize.clone(),
        voice_summarize: next.voice_summarize.clone(),
        mcp_guidance: next.mcp_guidance.clone(),
    };

    let mut history = load_history(store)?;
    history.insert(0, revision);
    history.truncate(MAX_HISTORY_REVISIONS);

    let config_json = serde_json::to_string(&next)
        .map_err(|e| RulesError::Store(StoreError::Sqlite(e.to_string())))?;
    let history_json = serde_json::to_string(&history)
        .map_err(|e| RulesError::Store(StoreError::Sqlite(e.to_string())))?;

    let conflict = store.with_conn_mut(|conn| {
        use rusqlite::OptionalExtension;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Other processes may administer the same instance through stdio.
        let version: u64 = tx.query_row(
            "SELECT json_extract(value, '$.version') FROM app_kv WHERE key=? AND trim(value)<>''",
            [KV_RULES_CONFIG], |row| row.get(0),
        ).optional()?.unwrap_or(0);
        if version != next_version-1 { return Ok(Some(version)); }
        for (key,value) in [(KV_RULES_CONFIG, config_json),(KV_RULES_HISTORY, history_json)] {
            tx.execute("INSERT INTO app_kv(key,value,updated_at) VALUES (?,?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
                rusqlite::params![key,value,next.updated_at])?;
        }
        tx.commit()?;
        Ok(None)
    })?;
    if let Some(current) = conflict {
        return Err(RulesError::Conflict {
            expected: next_version - 1,
            current,
        });
    }

    Ok(next.into_bundle())
}

fn load_stored_rules(store: &Store) -> Result<StoredRules, StoreError> {
    match store.get_kv(KV_RULES_CONFIG)? {
        None => Ok(StoredRules::defaults()),
        Some(raw) if raw.trim().is_empty() => Ok(StoredRules::defaults()),
        Some(raw) => serde_json::from_str::<StoredRules>(&raw)
            .map(|mut stored| {
                if stored.package.is_none() {
                    // Legacy saves included both defaults even when only MCP guidance changed.
                    if stored.project_organize == LEGACY_PROJECT {
                        stored.project_organize = BUILTIN.project_organize.clone();
                    }
                    if stored.voice_summarize == LEGACY_VOICE {
                        stored.voice_summarize = BUILTIN.voice_summarize.clone();
                    }
                    stored.project_custom = stored.project_organize != BUILTIN.project_organize;
                    stored.voice_custom = stored.voice_summarize != BUILTIN.voice_summarize;
                    stored.package = Some(BUILTIN.clone());
                } else if stored
                    .package
                    .as_ref()
                    .is_some_and(|p| p.edition < BUILTIN.edition)
                {
                    if !stored.project_custom {
                        stored.project_organize = BUILTIN.project_organize.clone();
                    }
                    if !stored.voice_custom {
                        stored.voice_summarize = BUILTIN.voice_summarize.clone();
                    }
                    stored.package = Some(BUILTIN.clone());
                }
                stored
            })
            .map_err(|e| StoreError::Sqlite(format!("invalid {KV_RULES_CONFIG} JSON: {e}"))),
    }
}

fn load_history(store: &Store) -> Result<Vec<RulesRevision>, StoreError> {
    match store.get_kv(KV_RULES_HISTORY)? {
        None => Ok(Vec::new()),
        Some(raw) if raw.trim().is_empty() => Ok(Vec::new()),
        Some(raw) => serde_json::from_str::<Vec<RulesRevision>>(&raw)
            .map_err(|e| StoreError::Sqlite(format!("invalid {KV_RULES_HISTORY} JSON: {e}"))),
    }
}

fn validate_required_rule(key: &str, raw: &str) -> Result<String, RulesError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RulesError::Validation(format!(
            "rule '{key}' must not be empty"
        )));
    }
    if trimmed.len() > MAX_RULE_BYTES {
        return Err(RulesError::Validation(format!(
            "rule '{key}' exceeds maximum size of {MAX_RULE_BYTES} bytes"
        )));
    }
    Ok(trimmed.to_string())
}

fn validate_optional_rule(key: &str, raw: &str) -> Result<String, RulesError> {
    let trimmed = raw.trim();
    if trimmed.len() > MAX_RULE_BYTES {
        return Err(RulesError::Validation(format!(
            "rule '{key}' exceeds maximum size of {MAX_RULE_BYTES} bytes"
        )));
    }
    Ok(trimmed.to_string())
}

fn clean_metadata(raw: &str, max_chars: usize, fallback: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    trimmed.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::generate_uuid_v4;
    use std::path::PathBuf;

    struct TempStore {
        dir: PathBuf,
        store: Store,
    }

    impl TempStore {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("memophin-rules-test-{}", generate_uuid_v4()));
            let store = Store::open(&dir, false).expect("open temp store");
            Self { dir, store }
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn hot_swap_preserves_overrides_reopens_and_resets_to_active_defaults() {
        let ts = TempStore::new();
        let mut package = BUILTIN.clone();
        package.edition += 1;
        package.guidance.insert("agent.admin.en".into(), "test guidance".into());
        package.voice_summarize = "新版语音".into();
        package.project_organize = "新版项目".into();
        let patch = RulesPatch {
            project_organize: Some("自定义".into()),
            ..Default::default()
        };
        update_rules(&ts.store, 0, patch, "owner", "test").unwrap();
        let install = || {
            change_package(
                &ts.store,
                1,
                PackageChange::Install(package.clone()),
                "owner",
            )
        };
        let current = install().unwrap();
        assert_eq!(current.project_organize, "自定义");
        assert_eq!(current.voice_summarize, "新版语音");
        assert_eq!(guidance(&ts.store, "agent.admin.en").as_deref(), Some("test guidance"));
        let other = TempStore::new();
        assert_eq!(guidance(&other.store, "agent.admin.en").as_deref(), BUILTIN.guidance("agent.admin.en"));
        assert_eq!(current.customized_keys, ["project_organize"]);
        assert!(matches!(install(), Err(RulesError::Conflict { .. })));
        let store = Store::open(&ts.dir, false).unwrap();
        assert_eq!(get_rules(&store).unwrap(), current);
        assert!(
            change_package(&store, 2, PackageChange::Install(package.clone()), "owner").is_err()
        );
        package.schema += 1;
        package.edition += 1;
        assert!(change_package(&store, 2, PackageChange::Install(package), "owner").is_err());
        assert_eq!(get_rules(&store).unwrap(), current);
        let reset = reset_rules(&store, 2, Some("project_organize"), "owner").unwrap();
        assert_eq!(reset.project_organize, "新版项目");
        let back = change_package(&store, 3, PackageChange::Previous, "owner").unwrap();
        assert_eq!(back.package, *BUILTIN);
        assert_eq!(back.digest, default_rules_bundle().digest);
    }

    #[test]
    fn legacy_customization_survives_matching_package_and_rollback() {
        let ts = TempStore::new();
        ts.store.set_kv(KV_RULES_CONFIG,&serde_json::json!({
            "version":8,"project_organize":"已定规则","voice_summarize":LEGACY_VOICE,"mcp_guidance":{"zh":"保留指引","en":""}
        }).to_string()).unwrap();
        let old = get_rules(&ts.store).unwrap();
        assert_eq!(old.voice_summarize, BUILTIN.voice_summarize);
        let mut package = BUILTIN.clone();
        package.edition += 1;
        package.project_organize = old.project_organize.clone();
        change_package(&ts.store, 8, PackageChange::Install(package), "owner").unwrap();
        let back = change_package(&ts.store, 9, PackageChange::Previous, "owner").unwrap();
        assert_eq!(back.project_organize, "已定规则");
        assert_eq!(back.mcp_guidance.zh, "保留指引");
    }

    #[test]
    fn failed_history_write_keeps_active_rules() {
        let ts = TempStore::new();
        ts.store.with_conn(|conn| {
            conn.execute_batch("CREATE TRIGGER fail_rules BEFORE INSERT ON app_kv WHEN NEW.key='rules.history.v1' BEGIN SELECT RAISE(ABORT,'full'); END;")?;
            Ok(())
        }).unwrap();
        let mut package = BUILTIN.clone();
        package.edition += 1;
        assert!(change_package(&ts.store, 0, PackageChange::Install(package), "owner").is_err());
        assert_eq!(get_rules(&ts.store).unwrap(), default_rules_bundle());
    }

    #[test]
    fn local_instructions_and_locket_counterexamples_are_scoped() {
        let r = default_rules_bundle();
        assert!(r.voice_prompt(true).contains("先看谁在回应谁"));
        assert!(!r.voice_prompt(false).contains("先看谁在回应谁"));
        assert!(r.project_prompt(true).contains("先按来源、会话"));
        assert!(!r.project_prompt(false).contains("先按来源、会话"));
        assert!(r.project_prompt(false).contains("不能用补报"));
        assert!(r.project_prompt(false).contains("无回复均不算完成"));
        assert!(r.voice_prompt(false).contains("明显不是在回应或交流"));
    }

    #[test]
    fn default_rules_follow_d6_raw_dialogue_first() {
        let ts = TempStore::new();
        let bundle = get_rules(&ts.store).unwrap();
        assert_eq!(bundle.version, 0);
        assert!(bundle.customized_keys.is_empty());
        assert!(bundle.updated_at.is_none());
        assert!(bundle.updated_by.is_none());
        assert_eq!(bundle.digest.len(), 16);
        assert!(bundle.project_organize.contains("D6"));
        assert!(bundle
            .project_organize
            .contains("不要求 Agent 预先撰写接手摘要"));
        assert!(bundle.voice_summarize.contains("「我」"));
        assert_eq!(bundle.mcp_guidance, McpGuidance::default());
        assert!(bundle
            .permissions_note
            .contains("never expand token permissions"));
    }

    #[test]
    fn update_and_conflict_and_history() {
        let ts = TempStore::new();
        let v1 = update_rules(
            &ts.store,
            0,
            RulesPatch {
                project_organize: Some("Custom project organizer rule".into()),
                mcp_guidance: Some(McpGuidance {
                    zh: "补充中文指引".into(),
                    en: "Supplemental English guidance".into(),
                }),
                ..Default::default()
            },
            "owner",
            "tune prompts",
        )
        .unwrap();

        assert_eq!(v1.version, 1);
        assert_eq!(v1.project_organize, "Custom project organizer rule");
        assert_eq!(v1.mcp_guidance.zh, "补充中文指引");
        assert_eq!(v1.mcp_guidance.en, "Supplemental English guidance");
        assert_eq!(v1.customized_keys, vec!["project_organize", "mcp_guidance"]);
        assert_eq!(v1.updated_by.as_deref(), Some("owner"));
        assert!(v1.updated_at.is_some());

        // Stale version fails with Conflict without changing state.
        let err = update_rules(
            &ts.store,
            0,
            RulesPatch {
                voice_summarize: Some("Should not land".into()),
                ..Default::default()
            },
            "owner",
            "stale write",
        )
        .unwrap_err();
        assert!(matches!(
            err,
            RulesError::Conflict {
                expected: 0,
                current: 1
            }
        ));
        assert_eq!(
            get_rules(&ts.store).unwrap().voice_summarize,
            BUILTIN.voice_summarize
        );

        // History records revision 1.
        let hist = list_rules_history(&ts.store, 10).unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].version, 1);
        assert_eq!(hist[0].actor, "owner");
        assert_eq!(hist[0].reason, "tune prompts");
        assert_eq!(
            hist[0].changed_keys,
            vec!["project_organize", "mcp_guidance"]
        );
    }

    #[test]
    fn reset_single_and_all_rules() {
        let ts = TempStore::new();
        let v1 = update_rules(
            &ts.store,
            0,
            RulesPatch {
                project_organize: Some("Custom P".into()),
                voice_summarize: Some("Custom V".into()),
                mcp_guidance: Some(McpGuidance {
                    zh: "自定义".into(),
                    en: "Custom".into(),
                }),
            },
            "owner",
            "customize all",
        )
        .unwrap();
        assert_eq!(v1.version, 1);
        assert_eq!(v1.customized_keys.len(), 3);

        // Reset one rule.
        let v2 = reset_rules(&ts.store, 1, Some("voice_summarize"), "owner").unwrap();
        assert_eq!(v2.version, 2);
        assert_eq!(v2.voice_summarize, BUILTIN.voice_summarize);
        assert_eq!(v2.project_organize, "Custom P");
        assert_eq!(v2.customized_keys, vec!["project_organize", "mcp_guidance"]);

        // Stale reset conflicts.
        let conflict = reset_rules(&ts.store, 1, None, "owner").unwrap_err();
        assert!(matches!(
            conflict,
            RulesError::Conflict {
                expected: 1,
                current: 2
            }
        ));

        // Reset all rules.
        let v3 = reset_rules(&ts.store, 2, None, "owner").unwrap();
        assert_eq!(v3.version, 3);
        assert!(v3.customized_keys.is_empty());
        assert_eq!(v3.project_organize, BUILTIN.project_organize);
        assert_eq!(v3.voice_summarize, BUILTIN.voice_summarize);
        assert_eq!(v3.mcp_guidance, McpGuidance::default());

        let hist = list_rules_history(&ts.store, 10).unwrap();
        assert_eq!(hist.len(), 3);
        assert_eq!(hist[0].version, 3);
        assert_eq!(hist[0].reason, "reset:all");
        assert_eq!(hist[1].version, 2);
        assert_eq!(hist[1].reason, "reset:voice_summarize");
    }

    #[test]
    fn validates_bounds_empty_and_unknown_keys() {
        let ts = TempStore::new();

        // Empty patch rejected.
        assert!(matches!(
            update_rules(&ts.store, 0, RulesPatch::default(), "owner", "empty"),
            Err(RulesError::Validation(_))
        ));

        // Blank required rule rejected.
        assert!(matches!(
            update_rules(
                &ts.store,
                0,
                RulesPatch {
                    project_organize: Some("   \n  ".into()),
                    ..Default::default()
                },
                "owner",
                "blank"
            ),
            Err(RulesError::Validation(_))
        ));

        // Oversize rule (> 16 KiB) rejected.
        let too_big = "a".repeat(MAX_RULE_BYTES + 1);
        assert!(matches!(
            update_rules(
                &ts.store,
                0,
                RulesPatch {
                    voice_summarize: Some(too_big.clone()),
                    ..Default::default()
                },
                "owner",
                "too big"
            ),
            Err(RulesError::Validation(_))
        ));
        assert!(matches!(
            update_rules(
                &ts.store,
                0,
                RulesPatch {
                    mcp_guidance: Some(McpGuidance {
                        zh: too_big,
                        en: String::new(),
                    }),
                    ..Default::default()
                },
                "owner",
                "too big guidance"
            ),
            Err(RulesError::Validation(_))
        ));

        // Empty or unknown reset key rejected.
        assert!(matches!(
            reset_rules(&ts.store, 0, Some(""), "owner"),
            Err(RulesError::Validation(_))
        ));
        assert!(matches!(
            reset_rules(&ts.store, 0, Some("nonexistent"), "owner"),
            Err(RulesError::Validation(_))
        ));

        // Unknown JSON patch field rejected by deny_unknown_fields.
        let bad_json = r#"{"unknown_rule":"nope"}"#;
        assert!(serde_json::from_str::<RulesPatch>(bad_json).is_err());

        // Optional mcp_guidance allows clearing back to empty strings.
        let cleared = update_rules(
            &ts.store,
            0,
            RulesPatch {
                mcp_guidance: Some(McpGuidance {
                    zh: "  ".into(),
                    en: "  ".into(),
                }),
                ..Default::default()
            },
            "owner",
            "clear optional guidance",
        )
        .unwrap();
        assert_eq!(cleared.mcp_guidance, McpGuidance::default());
        assert!(cleared.customized_keys.is_empty());
    }

    #[test]
    fn history_is_bounded_to_latest_20_revisions() {
        let ts = TempStore::new();
        for i in 0..25u64 {
            let updated = update_rules(
                &ts.store,
                i,
                RulesPatch {
                    project_organize: Some(format!("Rule version {}", i + 1)),
                    ..Default::default()
                },
                "owner",
                &format!("rev {}", i + 1),
            )
            .unwrap();
            assert_eq!(updated.version, i + 1);
        }

        let all_hist = list_rules_history(&ts.store, 100).unwrap();
        assert_eq!(all_hist.len(), MAX_HISTORY_REVISIONS);
        assert_eq!(all_hist[0].version, 25);
        assert_eq!(all_hist[MAX_HISTORY_REVISIONS - 1].version, 6);

        let top_3 = list_rules_history(&ts.store, 3).unwrap();
        assert_eq!(top_3.len(), 3);
        assert_eq!(top_3[0].version, 25);
        assert_eq!(top_3[2].version, 23);

        assert!(list_rules_history(&ts.store, 0).unwrap().is_empty());
    }

    #[test]
    fn read_only_store_rejects_mutations() {
        let ts = TempStore::new();
        let ro = Store::open(&ts.dir, true).unwrap();
        assert!(get_rules(&ro).is_ok());
        assert!(matches!(
            update_rules(
                &ro,
                0,
                RulesPatch {
                    project_organize: Some("nope".into()),
                    ..Default::default()
                },
                "owner",
                "ro"
            ),
            Err(RulesError::Store(StoreError::ReadOnly))
        ));
        assert!(matches!(
            reset_rules(&ro, 0, None, "owner"),
            Err(RulesError::Store(StoreError::ReadOnly))
        ));
    }

    #[test]
    fn corrupt_kv_json_fails_explicitly() {
        let ts = TempStore::new();
        ts.store.set_kv(KV_RULES_CONFIG, "{broken").unwrap();
        assert!(get_rules(&ts.store).is_err());

        ts.store.set_kv(KV_RULES_HISTORY, "[broken").unwrap();
        assert!(list_rules_history(&ts.store, 5).is_err());
    }
}
