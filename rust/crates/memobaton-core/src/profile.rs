//! Per-source user memory profile facts (`user_profile_facts`) and optional LLM synthesis.
//!
//! Each source (e.g. `owner`, `agent:<id>`, `voice`) stores its own profile facts independently
//! so Agents can query raw facts per Agent/source even when no LLM is configured.
//! When an LLM is configured, `synthesize_profile` merges all sources (preferring owner-confirmed
//! facts and newer explicit corrections) into a `memories(kind='profile')` summary.

use crate::llm::{strip_code_fences, strip_think_tags, ChatMessage, LlmProvider};
use crate::store::{to_iso, Principal, Store, StoreError};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

pub const PROFILE_SYNTHESIS_WATERMARK_KV: &str = "profile.synthesis.watermark.v1";

pub const VALID_CATEGORIES: &[&str] = &[
    "preference",
    "identity",
    "background",
    "workflow",
    "constraint",
    "note",
];

const MAX_KEY_CHARS: usize = 80;
const MAX_STATEMENT_CHARS: usize = 500;
const MAX_FACTS_PER_SOURCE: usize = 200;

const SYNTHESIS_PROMPT: &str = "\
你是用户的长期记忆画像整理助手。请根据下方「各来源记录的用户画像事实」（每条标注了来源、是否主人已确认、更新时间和内容），\
综合整理出一份简洁、准确、可直接供其他 AI Agent 参考的用户长期画像。\n\
规则：\n\
- 主人已确认（confirmed=true）的事实优先级最高。\n\
- 同一主题存在冲突时，以主人已确认或更新时间更晚的明确表述为准；保留互不冲突的补充信息。\n\
- 用第三人称或清晰的条目概括（例如身份背景、协作偏好、工作流习惯、长期约束）。\n\
- 不要编造输入中不存在的事实，不要把短期任务或临时进度写入长期画像。\n\
只输出整理后的画像正文（纯文本或简洁 Markdown 列表），不要输出 JSON 或多余寒暄。";

#[derive(Debug, Clone)]
pub enum ProfileError {
    Invalid(String),
    Forbidden(String),
    NotFound,
    Store(StoreError),
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProfileError::Invalid(m) => write!(f, "{m}"),
            ProfileError::Forbidden(m) => write!(f, "{m}"),
            ProfileError::NotFound => write!(f, "profile fact not found"),
            ProfileError::Store(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ProfileError {}

impl From<StoreError> for ProfileError {
    fn from(value: StoreError) -> Self {
        ProfileError::Store(value)
    }
}

impl From<rusqlite::Error> for ProfileError {
    fn from(value: rusqlite::Error) -> Self {
        ProfileError::Store(StoreError::from(value))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileFact {
    pub id: i64,
    pub source: String,
    pub source_label: String,
    pub category: String,
    pub fact_key: String,
    pub statement: String,
    pub confirmed: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UpsertProfileFactInput {
    pub category: String,
    pub fact_key: String,
    pub statement: String,
    #[serde(default)]
    pub confirmed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileSourceSummary {
    pub source: String,
    pub source_label: String,
    pub count: usize,
    pub latest_updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SynthesizedProfile {
    pub memory_id: i64,
    pub text: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileBackgroundPerson {
    pub name: String,
    pub aliases: Vec<String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileBackgroundTerm {
    pub term: String,
    pub aliases: Vec<String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileView {
    pub synthesized: Option<SynthesizedProfile>,
    pub facts: Vec<ProfileFact>,
    pub by_source: BTreeMap<String, Vec<ProfileFact>>,
    pub sources: Vec<ProfileSourceSummary>,
    pub people_notes: Vec<ProfileBackgroundPerson>,
    pub glossary_terms: Vec<ProfileBackgroundTerm>,
}

pub fn ensure_schema(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS user_profile_facts (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            source TEXT NOT NULL,
            source_label TEXT NOT NULL DEFAULT '',
            category TEXT NOT NULL,
            fact_key TEXT NOT NULL,
            statement TEXT NOT NULL,
            confirmed INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(source, category, fact_key)
        );
        CREATE INDEX IF NOT EXISTS idx_user_profile_facts_source
            ON user_profile_facts(source, updated_at DESC);",
    )
    .map_err(StoreError::from)
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool, StoreError> {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
        [name],
        |_| Ok(()),
    )
    .optional()
    .map(|opt| opt.is_some())
    .map_err(StoreError::from)
}

fn normalize_category(raw: &str) -> Result<String, ProfileError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Ok("preference".to_string());
    }
    if VALID_CATEGORIES.contains(&trimmed.as_str()) {
        Ok(trimmed)
    } else {
        Err(ProfileError::Invalid(format!(
            "无效的画像分类：{trimmed}（可选：{}）",
            VALID_CATEGORIES.join(", ")
        )))
    }
}

fn normalize_key(raw: &str) -> Result<String, ProfileError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProfileError::Invalid("缺少 fact_key".to_string()));
    }
    if trimmed.chars().count() > MAX_KEY_CHARS {
        return Err(ProfileError::Invalid(format!(
            "fact_key 过长（最多 {MAX_KEY_CHARS} 字）"
        )));
    }
    Ok(trimmed.to_string())
}

fn normalize_statement(raw: &str) -> Result<String, ProfileError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ProfileError::Invalid("缺少画像内容 statement".to_string()));
    }
    if trimmed.chars().count() > MAX_STATEMENT_CHARS {
        return Err(ProfileError::Invalid(format!(
            "画像内容过长（最多 {MAX_STATEMENT_CHARS} 字）"
        )));
    }
    Ok(trimmed.to_string())
}

/// Resolve the authoritative write source for a principal.
/// Owners write as `"owner"`; Agents are always bound server-side to `"agent:<id>"`.
pub fn actor_source(principal: Option<&Principal>) -> (String, String, bool) {
    match principal {
        None => ("owner".to_string(), "主人".to_string(), true),
        Some(p) if p.is_owner() => ("owner".to_string(), "主人".to_string(), true),
        Some(p) => (
            format!("agent:{}", p.id),
            if p.name.trim().is_empty() {
                format!("agent:{}", p.id)
            } else {
                p.name.trim().to_string()
            },
            false,
        ),
    }
}

pub fn upsert_profile_fact(
    store: &Store,
    source: &str,
    source_label: &str,
    input: UpsertProfileFactInput,
    is_owner_actor: bool,
) -> Result<ProfileFact, ProfileError> {
    if store.read_only {
        return Err(ProfileError::Store(StoreError::ReadOnly));
    }
    let category = normalize_category(&input.category)?;
    let fact_key = normalize_key(&input.fact_key)?;
    let statement = normalize_statement(&input.statement)?;
    let confirmed = if is_owner_actor {
        input.confirmed.unwrap_or(true)
    } else {
        false
    };
    let clean_source = source.trim();
    if clean_source.is_empty() {
        return Err(ProfileError::Invalid("source 不能为空".to_string()));
    }
    let clean_label = source_label.trim();
    let now = to_iso(Utc::now());

    store.with_conn_mut(|conn| {
        ensure_schema(conn)?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM user_profile_facts WHERE source = ?1 AND NOT (category = ?2 AND fact_key = ?3)",
            params![clean_source, category, fact_key],
            |r| r.get(0),
        )?;
        if count as usize >= MAX_FACTS_PER_SOURCE {
            return Err(StoreError::Io(format!(
                "单个来源最多保存 {MAX_FACTS_PER_SOURCE} 条画像事实"
            )));
        }
        conn.execute(
            "INSERT INTO user_profile_facts(source, source_label, category, fact_key, statement, confirmed, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(source, category, fact_key) DO UPDATE SET
               source_label = excluded.source_label,
               statement = excluded.statement,
               confirmed = excluded.confirmed,
               updated_at = excluded.updated_at",
            params![
                clean_source,
                clean_label,
                category,
                fact_key,
                statement,
                if confirmed { 1i64 } else { 0i64 },
                now,
            ],
        )?;
        conn.query_row(
            "SELECT id, source, source_label, category, fact_key, statement, confirmed, created_at, updated_at
             FROM user_profile_facts
             WHERE source = ?1 AND category = ?2 AND fact_key = ?3",
            params![clean_source, category, fact_key],
            |r| {
                Ok(ProfileFact {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    source_label: r.get(2)?,
                    category: r.get(3)?,
                    fact_key: r.get(4)?,
                    statement: r.get(5)?,
                    confirmed: r.get::<_, i64>(6)? != 0,
                    created_at: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            },
        )
        .map_err(StoreError::from)
    })
    .map_err(ProfileError::from)
}

pub fn delete_profile_fact(
    store: &Store,
    id: i64,
    actor: Option<&Principal>,
) -> Result<bool, ProfileError> {
    if store.read_only {
        return Err(ProfileError::Store(StoreError::ReadOnly));
    }
    let is_owner = actor.is_none_or(Principal::is_owner);
    let own_source = actor.map(|p| format!("agent:{}", p.id));
    let can_delete_own = actor.is_some_and(|p| p.has_scope("delete:own"));

    let row_source: Option<String> = store.with_conn(|conn| {
        if !table_exists(conn, "user_profile_facts")? {
            return Ok(None);
        }
        conn.query_row(
            "SELECT source FROM user_profile_facts WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    })?;
    let Some(source) = row_source else {
        return Ok(false);
    };
    if !is_owner && !(can_delete_own && own_source.as_deref() == Some(source.as_str())) {
        return Err(ProfileError::Forbidden("仅 owner 或该条目创建者（含 delete:own）可删除".to_string()));
    }
    let changed = store.with_conn_mut(|conn| {
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let key_row: Option<(String, String, String)> = tx
            .query_row(
                "SELECT source, category, fact_key FROM user_profile_facts WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let changed = tx.execute("DELETE FROM user_profile_facts WHERE id = ?1", [id])?;
        if changed > 0 {
            if let Some((src, cat, fk)) = key_row {
                let entity_id = format!("{src}|{cat}|{fk}");
                crate::center_sync::record_tombstone_tx(&tx, "profile_fact", &entity_id)?;
            }
        }
        tx.commit()?;
        Ok(changed)
    })?;
    Ok(changed > 0)
}

/// Read the profile view.
/// `filter_source` matches either exact `source` (e.g. `"owner"`, `"agent:2"`) or `source_label`
/// (case-insensitive, e.g. `"claude-code"`), allowing any Agent to query by source/Agent name
/// even when no LLM synthesis is available.
pub fn get_profile_view(
    store: &Store,
    filter_source: Option<&str>,
) -> Result<ProfileView, StoreError> {
    let filter = filter_source
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());

    store.with_conn(|conn| {
        let synthesized = conn
            .query_row(
                "SELECT m.id, m.text, m.created_at
                 FROM memories m
                 WHERE m.kind = 'profile'
                   AND NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id)
                 ORDER BY m.created_at DESC, m.id DESC
                 LIMIT 1",
                [],
                |r| {
                    Ok(SynthesizedProfile {
                        memory_id: r.get(0)?,
                        text: r.get(1)?,
                        updated_at: r.get(2)?,
                    })
                },
            )
            .optional()?;

        let all_facts: Vec<ProfileFact> = if table_exists(conn, "user_profile_facts")? {
            let mut stmt = conn.prepare(
                "SELECT id, source, source_label, category, fact_key, statement, confirmed, created_at, updated_at
                 FROM user_profile_facts
                 ORDER BY confirmed DESC, updated_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ProfileFact {
                    id: r.get(0)?,
                    source: r.get(1)?,
                    source_label: r.get(2)?,
                    category: r.get(3)?,
                    fact_key: r.get(4)?,
                    statement: r.get(5)?,
                    confirmed: r.get::<_, i64>(6)? != 0,
                    created_at: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };

        let mut source_map: BTreeMap<String, ProfileSourceSummary> = BTreeMap::new();
        for f in &all_facts {
            source_map
                .entry(f.source.clone())
                .and_modify(|s| {
                    s.count += 1;
                    if f.updated_at > s.latest_updated_at {
                        s.latest_updated_at = f.updated_at.clone();
                    }
                    if s.source_label.is_empty() && !f.source_label.is_empty() {
                        s.source_label = f.source_label.clone();
                    }
                })
                .or_insert_with(|| ProfileSourceSummary {
                    source: f.source.clone(),
                    source_label: f.source_label.clone(),
                    count: 1,
                    latest_updated_at: f.updated_at.clone(),
                });
        }
        let sources: Vec<ProfileSourceSummary> = source_map.into_values().collect();

        let facts: Vec<ProfileFact> = all_facts
            .into_iter()
            .filter(|f| match &filter {
                None => true,
                Some(q) => {
                    f.source.to_ascii_lowercase() == *q
                        || (!f.source_label.is_empty()
                            && f.source_label.to_ascii_lowercase() == *q)
                }
            })
            .collect();

        let mut by_source: BTreeMap<String, Vec<ProfileFact>> = BTreeMap::new();
        for f in &facts {
            by_source.entry(f.source.clone()).or_default().push(f.clone());
        }

        let people_notes: Vec<ProfileBackgroundPerson> = if table_exists(conn, "people_notes")? {
            let mut stmt = conn.prepare(
                "SELECT name, aliases_json, note FROM people_notes
                 WHERE confirmed = 1 ORDER BY updated_at DESC, id DESC LIMIT 50",
            )?;
            let rows = stmt.query_map([], |r| {
                let aliases_raw: String = r.get(1)?;
                let aliases: Vec<String> =
                    serde_json::from_str(&aliases_raw).unwrap_or_default();
                Ok(ProfileBackgroundPerson {
                    name: r.get(0)?,
                    aliases,
                    note: r.get(2)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };

        let glossary_terms: Vec<ProfileBackgroundTerm> = if table_exists(conn, "glossary_terms")? {
            let mut stmt = conn.prepare(
                "SELECT term, aliases_json, note FROM glossary_terms
                 ORDER BY updated_at DESC, id DESC LIMIT 80",
            )?;
            let rows = stmt.query_map([], |r| {
                let aliases_raw: String = r.get(1)?;
                let aliases: Vec<String> =
                    serde_json::from_str(&aliases_raw).unwrap_or_default();
                Ok(ProfileBackgroundTerm {
                    term: r.get(0)?,
                    aliases,
                    note: r.get(2)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        } else {
            Vec::new()
        };

        Ok(ProfileView {
            synthesized,
            facts,
            by_source,
            sources,
            people_notes,
            glossary_terms,
        })
    })
}

/// Synthesize all per-source `user_profile_facts` into a single `memories(kind='profile')`
/// summary using the configured LLM provider. Raw per-source facts are never mutated.
pub async fn synthesize_profile(
    store: &Store,
    provider: &dyn LlmProvider,
    force: bool,
) -> Result<Option<SynthesizedProfile>, String> {
    if store.read_only {
        return Err("数据库处于只读模式".to_string());
    }
    let view = get_profile_view(store, None).map_err(|e| e.to_string())?;
    if view.facts.is_empty() {
        return Ok(view.synthesized);
    }
    let latest_marker = view
        .facts
        .iter()
        .map(|f| format!("{}:{}", f.id, f.updated_at))
        .collect::<Vec<_>>()
        .join("|");
    let people_marker = view
        .people_notes
        .iter()
        .map(|p| format!("{}:{}:{}", p.name, p.aliases.join(","), p.note))
        .collect::<Vec<_>>()
        .join("|");
    let watermark = format!(
        "{}|{}|{}",
        view.facts.len(),
        latest_marker,
        crate::store::hash_token(&people_marker)
    );
    if !force {
        if let Ok(Some(prev)) = store.get_kv(PROFILE_SYNTHESIS_WATERMARK_KV) {
            if prev == watermark && view.synthesized.is_some() {
                return Ok(view.synthesized);
            }
        }
    }

    let mut prompt = String::new();
    if !view.people_notes.is_empty() {
        prompt.push_str("参考人物与关系背景：\n");
        for p in &view.people_notes {
            let mut meta = Vec::new();
            if !p.aliases.is_empty() {
                meta.push(format!("别名：{}", p.aliases.join("、")));
            }
            if !p.note.trim().is_empty() {
                meta.push(format!("备注：{}", p.note.trim()));
            }
            if meta.is_empty() {
                prompt.push_str(&format!("- {}\n", p.name));
            } else {
                prompt.push_str(&format!("- {}（{}）\n", p.name, meta.join("；")));
            }
        }
        prompt.push('\n');
    }
    prompt.push_str("各来源记录的用户画像事实：\n");
    for f in &view.facts {
        let label = if f.source_label.is_empty() {
            f.source.as_str()
        } else {
            f.source_label.as_str()
        };
        prompt.push_str(&format!(
            "- [来源={}({}) | confirmed={} | 分类={} | 键={} | 更新={}] {}\n",
            f.source,
            label,
            f.confirmed,
            f.category,
            f.fact_key,
            f.updated_at,
            f.statement
        ));
    }

    let messages = vec![
        ChatMessage::system(SYNTHESIS_PROMPT),
        ChatMessage::user(prompt),
    ];
    let (cleaned, _resp) = crate::llm::chat_and_parse(
        provider,
        &messages,
        Some(1024),
        Some(0.2),
        |raw| {
            let cleaned = strip_code_fences(&strip_think_tags(raw)).trim().to_string();
            if cleaned.is_empty() {
                Err("模型返回的画像摘要为空".to_string())
            } else {
                Ok(cleaned)
            }
        },
    )
    .await
    .map_err(|e| format!("画像综合整理失败: {}", e.message()))?;

    let now = Utc::now();
    let details = json!({
        "fact_count": view.facts.len(),
        "sources": view.sources.iter().map(|s| s.source.clone()).collect::<Vec<_>>(),
        "model": provider.model_name(),
    })
    .to_string();
    let memory_id = store
        .with_conn_mut(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO sources(name, kind) VALUES ('system', 'system')",
                [],
            )?;
            let source_id: i64 = conn.query_row(
                "SELECT id FROM sources WHERE name = 'system'",
                [],
                |r| r.get(0),
            )?;
            conn.execute(
                "INSERT INTO memories(source_id, created_at, kind, text, title, details)
                 VALUES (?1, ?2, 'profile', ?3, ?4, ?5)",
                params![source_id, to_iso(now), cleaned, "综合用户记忆画像", details],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .map_err(|e| e.to_string())?;
    let _ = store.set_kv(PROFILE_SYNTHESIS_WATERMARK_KV, &watermark);
    Ok(Some(SynthesizedProfile {
        memory_id,
        text: cleaned,
        updated_at: to_iso(now),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::MockLlmProvider;
    use crate::store::generate_uuid_v4;

    #[test]
    fn per_source_facts_do_not_overwrite_and_filter_by_source_or_label() {
        let dir = std::env::temp_dir().join(format!("memobaton-profile-{}", generate_uuid_v4()));
        let store = Store::open(&dir, false).unwrap();

        let owner_fact = upsert_profile_fact(
            &store,
            "owner",
            "主人",
            UpsertProfileFactInput {
                category: "preference".into(),
                fact_key: "lang".into(),
                statement: "默认用中文沟通".into(),
                confirmed: Some(true),
            },
            true,
        )
        .unwrap();
        assert!(owner_fact.confirmed);

        // Two Agents write the same (category, fact_key) — each source stays isolated.
        let a1 = upsert_profile_fact(
            &store,
            "agent:1",
            "claude-code",
            UpsertProfileFactInput {
                category: "preference".into(),
                fact_key: "lang".into(),
                statement: "代码注释用英文".into(),
                confirmed: Some(true), // Must be ignored for non-owner
            },
            false,
        )
        .unwrap();
        assert!(!a1.confirmed);

        upsert_profile_fact(
            &store,
            "agent:2",
            "codex",
            UpsertProfileFactInput {
                category: "preference".into(),
                fact_key: "lang".into(),
                statement: "提交信息用中文".into(),
                confirmed: None,
            },
            false,
        )
        .unwrap();

        let all = get_profile_view(&store, None).unwrap();
        assert_eq!(all.facts.len(), 3);
        assert_eq!(all.by_source.len(), 3);
        assert!(all.synthesized.is_none()); // Works without LLM!

        let by_id = get_profile_view(&store, Some("agent:1")).unwrap();
        assert_eq!(by_id.facts.len(), 1);
        assert_eq!(by_id.facts[0].statement, "代码注释用英文");

        let by_label = get_profile_view(&store, Some("codex")).unwrap();
        assert_eq!(by_label.facts.len(), 1);
        assert_eq!(by_label.facts[0].statement, "提交信息用中文");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn synthesize_profile_merges_sources_and_skips_when_unchanged() {
        let dir = std::env::temp_dir().join(format!("memobaton-profile-llm-{}", generate_uuid_v4()));
        let store = Store::open(&dir, false).unwrap();
        upsert_profile_fact(
            &store,
            "owner",
            "主人",
            UpsertProfileFactInput {
                category: "workflow".into(),
                fact_key: "branch".into(),
                statement: "新需求单独开分支开发".into(),
                confirmed: Some(true),
            },
            true,
        )
        .unwrap();
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = std::sync::Arc::clone(&calls);
        let mock = MockLlmProvider::with_fn("mock", move |_| {
            calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("- 工作流：新需求单独开分支开发。".to_string())
        });
        let first = synthesize_profile(&store, &mock, false).await.unwrap().unwrap();
        assert!(first.text.contains("单独开分支"));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Unchanged watermark skips redundant LLM call.
        let second = synthesize_profile(&store, &mock, false).await.unwrap().unwrap();
        assert_eq!(second.memory_id, first.memory_id);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Force re-synthesizes.
        let third = synthesize_profile(&store, &mock, true).await.unwrap().unwrap();
        assert_ne!(third.memory_id, first.memory_id);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);

        // Empty output triggers 1 immediate retry.
        let retry_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let rc = std::sync::Arc::clone(&retry_calls);
        let retry_mock = MockLlmProvider::with_fn("mock", move |msgs| {
            if rc.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Ok("   ".to_string())
            } else {
                assert!(msgs.last().unwrap().content.contains("画像摘要为空"));
                Ok("- 工作流：重试后生成。".to_string())
            }
        });
        let retried = synthesize_profile(&store, &retry_mock, true).await.unwrap().unwrap();
        assert!(retried.text.contains("重试后生成"));
        assert_eq!(retry_calls.load(std::sync::atomic::Ordering::SeqCst), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
