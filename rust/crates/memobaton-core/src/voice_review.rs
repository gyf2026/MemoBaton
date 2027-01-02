//! LLM-driven commitment auto-review and cross-scene recent focus synthesis.

use crate::llm::{strip_code_fences, ChatMessage, LlmProvider};
use crate::store::{hash_token, to_iso, Store, StoreError};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

pub const RECENT_FOCUS_KV_KEY: &str = "voice.recent_focus.v1";

const COMMITMENT_CATEGORIES: [&str; 3] = ["decisions", "my_todos", "their_commitments"];
const COMMITMENT_WINDOW_DAYS: i64 = 30;
const RECENT_FOCUS_WINDOW_DAYS: i64 = 14;
const MAX_COMMITMENT_CANDIDATES: usize = 100;
const MAX_EVIDENCE_ITEMS: usize = 80;
const MAX_FOCUS_ITEMS: usize = 40;
const MAX_SNIPPET_CHARS: usize = 500;

const COMMITMENT_REVIEW_PROMPT: &str = "\
你在核对个人记录中尚未人工勾选的决策、我的待办和他人承诺。\
请只依据提供的「证据材料」判断每条事项是否已被更新的证据明确证实完成、取消或替代。\n\
规则：\n\
- 只有当证据时间戳晚于该事项，且内容明确证实已完成、取消或被新决定/新方案替代时，才标为 completed 或 superseded。\n\
- 仅仅再次提到、没有明确结论、或证据模糊时，保持 open（或省略该条）。\n\
- 若提供「参考人物」或「参考专名」，请用来对齐别名、称谓与人物关系，但不要仅凭背景臆测完成状态。\n\
- evidence_id 必须原样取自提供的证据编号（如 m:12 或 p:scope），不可编造。\n\
只返回 JSON：{\"reviews\":[{\"item\":1,\"status\":\"completed\",\"evidence_id\":\"m:12\",\"reason\":\"一句简短理由\"}]}。";

const RECENT_FOCUS_PROMPT: &str = "\
你在根据最近 14 天的语音记录与项目进展，提炼用户当前仍在推进的近期关注事项。\n\
规则：\n\
- 按主题或项目合并，突出进行中的目标、未解决的阻塞和下一步行动；跳过已完成或已关闭的内容。\n\
- 若提供「参考人物」或「参考专名」，请用来对齐不同记录中的人物别名、关系与专有术语。\n\
- evidence_ids 必须原样取自提供的材料编号，至少 1 个，不可编造。\n\
- 保持精炼、客观、可执行。\n\
只返回 JSON：{\"items\":[{\"title\":\"简短标题\",\"summary\":\"当前进展与核心结论\",\"project_id\":null,\"blockers\":[\"未解阻塞\"],\"next_steps\":[\"下一步\"],\"evidence_ids\":[\"m:12\"]}]}。";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommitmentReview {
    pub memory_id: String,
    pub category: String,
    pub item_key: String,
    pub status: String,
    pub evidence_memory_id: String,
    pub reason: String,
    pub reviewed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentFocusItem {
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default)]
    pub blockers: Vec<String>,
    #[serde(default)]
    pub next_steps: Vec<String>,
    #[serde(default)]
    pub evidence_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct RecentFocusState {
    pub updated_at: Option<String>,
    pub items: Vec<RecentFocusItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewRunSummary {
    pub commitments_updated: usize,
    pub recent_focus_count: usize,
    pub reviewed_at: String,
}

pub fn ensure_schema(conn: &Connection) -> Result<(), StoreError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS commitment_reviews (
            memory_id INTEGER NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
            category TEXT NOT NULL,
            item_key TEXT NOT NULL,
            status TEXT NOT NULL CHECK (status IN ('open','completed','superseded')),
            evidence_memory_id TEXT NOT NULL,
            reason TEXT NOT NULL DEFAULT '',
            reviewed_at TEXT NOT NULL,
            PRIMARY KEY (memory_id, category, item_key)
        );",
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

fn parse_ts(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(max_chars).collect();
        s.push('…');
        s
    }
}

fn parse_json_object(raw: &str) -> Option<Value> {
    let no_think = crate::llm::strip_think_tags(raw);
    let cleaned = strip_code_fences(&no_think).trim();
    if let Ok(val @ Value::Object(_)) = serde_json::from_str::<Value>(cleaned) {
        return Some(val);
    }
    let start = cleaned.find('{')?;
    let end = cleaned.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Value>(&cleaned[start..=end])
        .ok()
        .filter(Value::is_object)
}

fn project_summary_is_live(conn: &Connection, covered_ids_json: &str) -> bool {
    let Ok(ids) = serde_json::from_str::<Vec<String>>(covered_ids_json) else {
        return false;
    };
    if !table_exists(conn, "material_deletions").unwrap_or(false) || ids.is_empty() {
        return true;
    }
    let mut stmt = match conn.prepare(
        "SELECT EXISTS(SELECT 1 FROM material_deletions WHERE material_id = ?1)",
    ) {
        Ok(s) => s,
        Err(_) => return false,
    };
    !ids.iter().any(|id| {
        stmt.query_row([id], |r| r.get::<_, bool>(0))
            .unwrap_or(true)
    })
}

struct CommitmentCandidate {
    memory_id: i64,
    memory_id_str: String,
    category: String,
    item_key: String,
    text: String,
    at: DateTime<Utc>,
    at_iso: String,
    prior_status: Option<String>,
}

struct EvidenceEntry {
    id: String,
    at: DateTime<Utc>,
    at_iso: String,
    label: String,
    text: String,
}

fn collect_evidence_and_candidates(
    conn: &Connection,
    now: DateTime<Utc>,
) -> Result<(Vec<EvidenceEntry>, Vec<CommitmentCandidate>), StoreError> {
    let since_iso = to_iso(now - Duration::days(COMMITMENT_WINDOW_DAYS));
    let has_mem_del = table_exists(conn, "memory_deletions")?;
    let has_states = table_exists(conn, "commitment_states")?;
    let has_reviews = table_exists(conn, "commitment_reviews")?;
    let has_proj_summaries = table_exists(conn, "project_summaries")?;

    let del_sql = if has_mem_del {
        "AND NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id)"
    } else {
        ""
    };

    let mem_sql = format!(
        "SELECT m.id, s.name, s.kind, m.title, m.text, m.details,
                m.covers_from, m.covers_to, m.created_at
         FROM memories m
         JOIN sources s ON s.id = m.source_id
         WHERE m.kind IN ('activity','summary','conversation','observation')
           AND COALESCE(m.covers_to, m.covers_from, m.created_at) >= ?1
           {del_sql}
         ORDER BY COALESCE(m.covers_to, m.covers_from, m.created_at) DESC, m.id DESC
         LIMIT ?2"
    );

    let mut evidence: Vec<EvidenceEntry> = Vec::new();
    let mut manual_checked: HashSet<(i64, String, String)> = HashSet::new();
    if has_states {
        let mut st_stmt =
            conn.prepare("SELECT memory_id, category, item_key FROM commitment_states")?;
        let iter = st_stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in iter {
            manual_checked.insert(row?);
        }
    }

    let mut prior_reviews: HashMap<(i64, String, String), String> = HashMap::new();
    if has_reviews {
        let mut rv_stmt =
            conn.prepare("SELECT memory_id, category, item_key, status FROM commitment_reviews")?;
        let iter = rv_stmt.query_map([], |r| {
            Ok((
                (
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ),
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in iter {
            let (k, v) = row?;
            prior_reviews.insert(k, v);
        }
    }

    let mut raw_candidates: Vec<CommitmentCandidate> = Vec::new();
    {
        let mut stmt = conn.prepare(&mem_sql)?;
        let rows = stmt.query_map(params![since_iso, MAX_EVIDENCE_ITEMS as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, String>(8)?,
            ))
        })?;

        for row in rows {
            let (id, source_name, source_kind, title, text, details_raw, covers_from, covers_to, created_at) =
                row?;
            let at_str = covers_to
                .as_deref()
                .or(covers_from.as_deref())
                .unwrap_or(&created_at);
            let Some(at) = parse_ts(at_str).or_else(|| parse_ts(&created_at)) else {
                continue;
            };
            let id_str = format!("m:{id}");
            let snippet = if let Some(t) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                format!("{t}：{}", truncate_chars(&text, MAX_SNIPPET_CHARS))
            } else {
                truncate_chars(&text, MAX_SNIPPET_CHARS)
            };
            evidence.push(EvidenceEntry {
                id: id_str.clone(),
                at,
                at_iso: to_iso(at),
                label: source_name,
                text: snippet,
            });

            if !matches!(source_kind.as_str(), "device" | "mic" | "file") {
                continue;
            }
            let Some(raw_json) = details_raw.as_deref() else {
                continue;
            };
            let Ok(details) = serde_json::from_str::<Value>(raw_json) else {
                continue;
            };
            for cat in COMMITMENT_CATEGORIES {
                let mut seen_keys = HashSet::new();
                for entry in details[cat].as_array().into_iter().flatten() {
                    let Some(body) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let item_key = hash_token(body)[..16].to_string();
                    if !seen_keys.insert(item_key.clone()) {
                        continue;
                    }
                    let triple = (id, cat.to_string(), item_key.clone());
                    // Respect manual commitment_states unconditionally.
                    if manual_checked.contains(&triple) {
                        continue;
                    }
                    let prior_status = prior_reviews.get(&triple).cloned();
                    raw_candidates.push(CommitmentCandidate {
                        memory_id: id,
                        memory_id_str: id_str.clone(),
                        category: cat.to_string(),
                        item_key,
                        text: body.to_string(),
                        at,
                        at_iso: to_iso(at),
                        prior_status,
                    });
                }
            }
        }
    }

    if has_proj_summaries && evidence.len() < MAX_EVIDENCE_ITEMS {
        let remaining = (MAX_EVIDENCE_ITEMS - evidence.len()).max(1);
        let mut p_stmt = conn.prepare(
            "SELECT scope, project_id, summary, progress_json, decisions_json, updated_at, covered_material_ids_json
             FROM project_summaries
             WHERE status = 'ready' AND updated_at >= ?1
             ORDER BY updated_at DESC
             LIMIT ?2",
        )?;
        let rows = p_stmt.query_map(params![since_iso, remaining as i64], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?;
        for row in rows {
            let (scope, project_id, summary, progress_json, decisions_json, updated_at, covered_ids_json) = row?;
            if !project_summary_is_live(conn, &covered_ids_json) {
                continue;
            }
            let Some(at) = parse_ts(&updated_at) else {
                continue;
            };
            let mut parts = vec![truncate_chars(&summary, 280)];
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&progress_json) {
                let items: Vec<&str> = arr.iter().filter_map(Value::as_str).take(5).collect();
                if !items.is_empty() {
                    parts.push(format!("进展：{}", items.join("；")));
                }
            }
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&decisions_json) {
                let items: Vec<&str> = arr.iter().filter_map(Value::as_str).take(5).collect();
                if !items.is_empty() {
                    parts.push(format!("决策：{}", items.join("；")));
                }
            }
            evidence.push(EvidenceEntry {
                id: format!("p:{scope}"),
                at,
                at_iso: to_iso(at),
                label: project_id.unwrap_or_else(|| scope.clone()),
                text: truncate_chars(&parts.join(" "), MAX_SNIPPET_CHARS),
            });
        }
    }

    let Some(latest_evidence_at) = evidence.iter().map(|e| e.at).max() else {
        return Ok((evidence, Vec::new()));
    };

    let candidates: Vec<CommitmentCandidate> = raw_candidates
        .into_iter()
        .filter(|c| c.at < latest_evidence_at)
        .take(MAX_COMMITMENT_CANDIDATES)
        .collect();

    Ok((evidence, candidates))
}

/// Review un-checked voice commitments against newer voice/project evidence via LLM.
/// Never touches `commitment_states`. Validates cited evidence exists and is strictly newer.
pub async fn review_commitments(store: &Store, provider: &dyn LlmProvider) -> Result<usize, String> {
    if store.read_only {
        return Err("database opened in read-only mode".into());
    }
    let now = Utc::now();
    let (evidence, candidates) = store
        .with_conn(|conn| collect_evidence_and_candidates(conn, now))
        .map_err(|e| e.to_string())?;

    if evidence.is_empty() || candidates.is_empty() {
        return Ok(0);
    }

    let evidence_times: HashMap<String, DateTime<Utc>> =
        evidence.iter().map(|e| (e.id.clone(), e.at)).collect();

    let items_json: Vec<Value> = candidates
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            json!({
                "item": idx + 1,
                "memory_id": c.memory_id_str,
                "category": c.category,
                "at": c.at_iso,
                "text": c.text,
                "prior_status": c.prior_status.as_deref().unwrap_or("open"),
            })
        })
        .collect();
    let evidence_lines: Vec<String> = evidence
        .iter()
        .map(|e| format!("{} {} [{}] {}", e.id, e.at_iso, e.label, e.text))
        .collect();

    let mut user_content = format!(
        "待核对事项：\n{}\n\n证据材料：\n{}",
        serde_json::to_string(&items_json).unwrap_or_else(|_| "[]".into()),
        evidence_lines.join("\n")
    );
    let ref_block = crate::voice_context::build_reference_block(store, &user_content, &[]);
    if !ref_block.is_empty() {
        user_content.push_str("\n\n");
        user_content.push_str(&ref_block);
    }
    let messages = vec![
        ChatMessage::system(COMMITMENT_REVIEW_PROMPT),
        ChatMessage::user(user_content),
    ];

    let (validated, _) = crate::llm::chat_and_parse(
        provider,
        &messages,
        Some(2048),
        Some(0.1),
        |raw| {
            let parsed = parse_json_object(raw)
                .ok_or_else(|| "模型未返回合法 JSON 对象".to_string())?;
            let reviews = parsed
                .get("reviews")
                .and_then(Value::as_array)
                .ok_or_else(|| "模型响应缺少 reviews 数组".to_string())?;
            let mut out: Vec<(&CommitmentCandidate, &str, String, String)> = Vec::new();
            for entry in reviews {
                let Some(obj) = entry.as_object() else {
                    continue;
                };
                let Some(item_idx) = obj.get("item").and_then(Value::as_u64) else {
                    continue;
                };
                if item_idx == 0 || item_idx as usize > candidates.len() {
                    continue;
                }
                let Some(status) = obj.get("status").and_then(Value::as_str) else {
                    continue;
                };
                let status_str = match status {
                    "completed" => "completed",
                    "superseded" => "superseded",
                    "open" => "open",
                    _ => continue,
                };
                let evid = obj
                    .get("evidence_id")
                    .or_else(|| obj.get("evidence_memory_id"))
                    .or_else(|| obj.get("evidence"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if evid.is_empty() {
                    continue;
                }
                let candidate = &candidates[item_idx as usize - 1];
                // Cannot cite self, and cited evidence must exist and be strictly newer.
                if evid == candidate.memory_id_str {
                    continue;
                }
                let Some(evid_at) = evidence_times.get(evid) else {
                    continue;
                };
                if *evid_at <= candidate.at {
                    continue;
                }
                if status_str == "open" && candidate.prior_status.is_none() {
                    continue;
                }
                let reason = obj
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(|s| truncate_chars(s, 200))
                    .unwrap_or_default();
                out.push((candidate, status_str, evid.to_string(), reason));
            }
            Ok(out)
        },
    )
    .await
    .map_err(|e| e.message().to_string())?;

    let reviewed_at = to_iso(now);
    let updated = store
        .with_conn_mut(|conn| {
            ensure_schema(conn)?;
            let tx = conn.transaction()?;
            let has_states = table_exists(&tx, "commitment_states")?;
            let mut count = 0usize;
            for (c, status, evid, reason) in &validated {
                // Double-check inside transaction that user didn't manually toggle in the meantime.
                if has_states {
                    let exists = tx
                        .query_row(
                            "SELECT 1 FROM commitment_states
                             WHERE memory_id=?1 AND category=?2 AND item_key=?3 LIMIT 1",
                            params![c.memory_id, c.category, c.item_key],
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_some();
                    if exists {
                        continue;
                    }
                }
                tx.execute(
                    "INSERT INTO commitment_reviews(
                        memory_id, category, item_key, status, evidence_memory_id, reason, reviewed_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(memory_id, category, item_key) DO UPDATE SET
                        status=excluded.status,
                        evidence_memory_id=excluded.evidence_memory_id,
                        reason=excluded.reason,
                        reviewed_at=excluded.reviewed_at",
                    params![
                        c.memory_id,
                        c.category,
                        c.item_key,
                        status,
                        evid,
                        reason,
                        reviewed_at
                    ],
                )?;
                count += 1;
            }
            tx.commit()?;
            Ok(count)
        })
        .map_err(|e| e.to_string())?;

    Ok(updated)
}

/// Synthesize active cross-scene / cross-project recent focus (last 14 days) into `app_kv`.
pub async fn review_recent_focus(store: &Store, provider: &dyn LlmProvider) -> Result<usize, String> {
    if store.read_only {
        return Err("database opened in read-only mode".into());
    }
    let now = Utc::now();
    let since_iso = to_iso(now - Duration::days(RECENT_FOCUS_WINDOW_DAYS));

    let (materials, valid_ids) = store
        .with_conn(|conn| {
            let mut materials = Vec::new();
            let mut valid_ids = HashSet::new();

            let has_mem_del = table_exists(conn, "memory_deletions")?;
            let del_sql = if has_mem_del {
                "AND NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id)"
            } else {
                ""
            };
            let mem_sql = format!(
                "SELECT m.id, s.name, m.title, m.text, m.details,
                        COALESCE(m.covers_to, m.covers_from, m.created_at) AS at_iso
                 FROM memories m
                 JOIN sources s ON s.id = m.source_id
                 WHERE s.kind IN ('device','mic','file')
                   AND m.kind IN ('activity','summary','conversation','observation')
                   AND COALESCE(m.covers_to, m.covers_from, m.created_at) >= ?1
                   {del_sql}
                 ORDER BY at_iso DESC, m.id DESC
                 LIMIT 60"
            );
            let mut stmt = conn.prepare(&mem_sql)?;
            let rows = stmt.query_map([&since_iso], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?;
            for row in rows {
                let (id, source, title, text, details_raw, at_iso) = row?;
                let id_str = format!("m:{id}");
                valid_ids.insert(id_str.clone());
                let details: Value = details_raw
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_else(|| json!({}));
                materials.push(json!({
                    "id": id_str,
                    "kind": "voice",
                    "source": source,
                    "at": at_iso,
                    "title": title.unwrap_or_default(),
                    "summary": truncate_chars(&text, 400),
                    "decisions": details["decisions"],
                    "my_todos": details["my_todos"],
                    "their_commitments": details["their_commitments"],
                    "next": details["next"],
                }));
            }

            if table_exists(conn, "project_summaries")? {
                let mut p_stmt = conn.prepare(
                    "SELECT scope, project_id, summary, progress_json, decisions_json,
                            handoff_context, updated_at, covered_material_ids_json
                     FROM project_summaries
                     WHERE status = 'ready' AND updated_at >= ?1
                     ORDER BY updated_at DESC
                     LIMIT 30",
                )?;
                let rows = p_stmt.query_map([&since_iso], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                    ))
                })?;
                for row in rows {
                    let (scope, project_id, summary, progress_json, decisions_json, handoff, updated_at, covered_ids_json) =
                        row?;
                    if !project_summary_is_live(conn, &covered_ids_json) {
                        continue;
                    }
                    let id_str = format!("p:{scope}");
                    valid_ids.insert(id_str.clone());
                    let progress: Value =
                        serde_json::from_str(&progress_json).unwrap_or_else(|_| json!([]));
                    let decisions: Value =
                        serde_json::from_str(&decisions_json).unwrap_or_else(|_| json!([]));
                    materials.push(json!({
                        "id": id_str,
                        "kind": "project",
                        "project_id": project_id,
                        "at": updated_at,
                        "summary": truncate_chars(&summary, 400),
                        "progress": progress,
                        "decisions": decisions,
                        "handoff_context": truncate_chars(&handoff, 300),
                    }));
                }
            }

            Ok((materials, valid_ids))
        })
        .map_err(|e| e.to_string())?;

    let updated_at = to_iso(now);
    if materials.is_empty() {
        let state = RecentFocusState {
            updated_at: Some(updated_at),
            items: Vec::new(),
        };
        let encoded = serde_json::to_string(&state).map_err(|e| e.to_string())?;
        store
            .set_kv(RECENT_FOCUS_KV_KEY, &encoded)
            .map_err(|e| e.to_string())?;
        return Ok(0);
    }

    let content = serde_json::to_string(&materials).unwrap_or_else(|_| "[]".into());
    let ref_block = crate::voice_context::build_reference_block(store, &content, &[]);
    let user_msg = if ref_block.is_empty() {
        content
    } else {
        format!("{ref_block}\n\n材料：\n{content}")
    };
    let messages = vec![
        ChatMessage::system(RECENT_FOCUS_PROMPT),
        ChatMessage::user(user_msg),
    ];
    let (items, _) = crate::llm::chat_and_parse(
        provider,
        &messages,
        Some(2048),
        Some(0.1),
        |raw| {
            let parsed = parse_json_object(raw)
                .ok_or_else(|| "模型未返回合法 JSON 对象".to_string())?;
            let rows = parsed
                .get("items")
                .and_then(Value::as_array)
                .ok_or_else(|| "模型响应缺少 items 数组".to_string())?;
            let mut items = Vec::new();
            for row in rows.iter().take(MAX_FOCUS_ITEMS) {
                let Some(obj) = row.as_object() else {
                    continue;
                };
                let title = obj
                    .get("title")
                    .and_then(Value::as_str)
                    .map(|s| truncate_chars(s, 120))
                    .unwrap_or_default();
                let summary = obj
                    .get("summary")
                    .and_then(Value::as_str)
                    .map(|s| truncate_chars(s, 600))
                    .unwrap_or_default();
                if title.is_empty() || summary.is_empty() {
                    continue;
                }
                let mut seen_ev = HashSet::new();
                let evidence_ids: Vec<String> = obj
                    .get("evidence_ids")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|id| valid_ids.contains(*id) && seen_ev.insert((*id).to_string()))
                    .map(ToOwned::to_owned)
                    .collect();
                if evidence_ids.is_empty() {
                    continue;
                }
                let project_id = obj
                    .get("project_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                let blockers = extract_string_list(obj.get("blockers"), 10, 200);
                let next_steps = extract_string_list(obj.get("next_steps"), 10, 200);
                items.push(RecentFocusItem {
                    title,
                    summary,
                    project_id,
                    blockers,
                    next_steps,
                    evidence_ids,
                });
            }
            if !rows.is_empty() && items.is_empty() {
                return Err("模型返回的近期关注条目均未通过证据校验".into());
            }
            Ok(items)
        },
    )
    .await
    .map_err(|e| e.message().to_string())?;

    let state = RecentFocusState {
        updated_at: Some(updated_at),
        items,
    };
    let encoded = serde_json::to_string(&state).map_err(|e| e.to_string())?;
    store
        .set_kv(RECENT_FOCUS_KV_KEY, &encoded)
        .map_err(|e| e.to_string())?;
    Ok(state.items.len())
}

fn extract_string_list(val: Option<&Value>, max_items: usize, max_chars: usize) -> Vec<String> {
    val.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|s| truncate_chars(s, max_chars))
        .filter(|s| !s.is_empty())
        .take(max_items)
        .collect()
}

pub async fn run_reviews(
    store: &Store,
    provider: &dyn LlmProvider,
) -> Result<ReviewRunSummary, String> {
    let commitments_updated = review_commitments(store, provider).await?;
    let recent_focus_count = review_recent_focus(store, provider).await?;
    Ok(ReviewRunSummary {
        commitments_updated,
        recent_focus_count,
        reviewed_at: to_iso(Utc::now()),
    })
}

/// Remove or prune review artifacts referencing a deleted/purged memory ID.
pub fn prune_memory_from_reviews(conn: &Connection, memory_id: i64) -> Result<(), StoreError> {
    let mem_ref = format!("m:{memory_id}");
    if table_exists(conn, "commitment_reviews")? {
        conn.execute(
            "DELETE FROM commitment_reviews WHERE memory_id = ?1 OR evidence_memory_id = ?2",
            params![memory_id, mem_ref],
        )?;
    }
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM app_kv WHERE key = ?1",
            params![RECENT_FOCUS_KV_KEY],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(raw_json) = raw.filter(|s| !s.trim().is_empty()) {
        if let Ok(mut state) = serde_json::from_str::<RecentFocusState>(&raw_json) {
            let mut changed = false;
            state.items.retain_mut(|item| {
                let before = item.evidence_ids.len();
                item.evidence_ids.retain(|eid| eid != &mem_ref);
                if item.evidence_ids.len() != before {
                    changed = true;
                }
                before == 0 || !item.evidence_ids.is_empty()
            });
            if changed {
                let updated = serde_json::to_string(&state).unwrap_or_default();
                conn.execute(
                    "UPDATE app_kv SET value = ?1, updated_at = ?2 WHERE key = ?3",
                    params![updated, to_iso(Utc::now()), RECENT_FOCUS_KV_KEY],
                )?;
            }
        }
    }
    Ok(())
}

pub fn get_recent_focus(store: &Store) -> Result<RecentFocusState, StoreError> {
    let mut state = match store.get_kv(RECENT_FOCUS_KV_KEY)? {
        Some(raw) if !raw.trim().is_empty() => serde_json::from_str::<RecentFocusState>(&raw).unwrap_or_default(),
        _ => return Ok(RecentFocusState::default()),
    };
    if state.items.is_empty() {
        return Ok(state);
    }
    store.with_conn(|conn| {
        let has_mem_del = table_exists(conn, "memory_deletions")?;
        let mut live_mem = conn.prepare(if has_mem_del {
            "SELECT EXISTS(SELECT 1 FROM memories m WHERE m.id = ?1 AND NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = m.id))"
        } else {
            "SELECT EXISTS(SELECT 1 FROM memories m WHERE m.id = ?1)"
        })?;
        state.items.retain_mut(|item| {
            let had_refs = !item.evidence_ids.is_empty();
            item.evidence_ids.retain(|eid| {
                if let Some(num) = eid.strip_prefix("m:").and_then(|s| s.parse::<i64>().ok()) {
                    live_mem.query_row([num], |r| r.get::<_, bool>(0)).unwrap_or(false)
                } else {
                    true
                }
            });
            !had_refs || !item.evidence_ids.is_empty()
        });
        Ok(state)
    })
}

pub fn list_commitment_reviews(store: &Store) -> Result<Vec<CommitmentReview>, StoreError> {
    store.with_conn(|conn| {
        if !table_exists(conn, "commitment_reviews")? {
            return Ok(Vec::new());
        }
        let has_mem_del = table_exists(conn, "memory_deletions")?;
        let sql = if has_mem_del {
            "SELECT cr.memory_id, cr.category, cr.item_key, cr.status, cr.evidence_memory_id, cr.reason, cr.reviewed_at
             FROM commitment_reviews cr
             WHERE EXISTS (SELECT 1 FROM memories m WHERE m.id = cr.memory_id)
               AND NOT EXISTS (SELECT 1 FROM memory_deletions d WHERE d.memory_id = cr.memory_id)
               AND (
                   cr.evidence_memory_id IS NULL
                   OR cr.evidence_memory_id NOT LIKE 'm:%'
                   OR NOT EXISTS (
                       SELECT 1 FROM memory_deletions d
                       WHERE 'm:' || CAST(d.memory_id AS TEXT) = cr.evidence_memory_id
                   )
               )
             ORDER BY cr.reviewed_at DESC, cr.memory_id DESC"
        } else {
            "SELECT memory_id, category, item_key, status, evidence_memory_id, reason, reviewed_at
             FROM commitment_reviews
             ORDER BY reviewed_at DESC, memory_id DESC"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |r| {
            let id: i64 = r.get(0)?;
            Ok(CommitmentReview {
                memory_id: format!("m:{id}"),
                category: r.get(1)?,
                item_key: r.get(2)?,
                status: r.get(3)?,
                evidence_memory_id: r.get(4)?,
                reason: r.get(5)?,
                reviewed_at: r.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(StoreError::from)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::MockLlmProvider;
    use std::path::PathBuf;

    fn temp_store() -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "memobaton-voice-rev-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let store = Store::open(&dir.join("test.sqlite3"), false).unwrap();
        (store, dir)
    }

    fn insert_voice_memory(
        store: &Store,
        source: &str,
        title: &str,
        text: &str,
        details: &Value,
        at: DateTime<Utc>,
    ) -> i64 {
        let at_iso = to_iso(at);
        let details_str = serde_json::to_string(details).unwrap();
        store
            .with_conn_mut(|conn| {
                conn.execute(
                    "INSERT OR IGNORE INTO sources(name, kind) VALUES (?1, 'device')",
                    [source],
                )?;
                let sid: i64 =
                    conn.query_row("SELECT id FROM sources WHERE name=?1", [source], |r| {
                        r.get(0)
                    })?;
                conn.execute(
                    "INSERT INTO memories(source_id, created_at, kind, text, covers_from, covers_to, title, details)
                     VALUES (?1, ?2, 'activity', ?3, ?2, ?2, ?4, ?5)",
                    params![sid, at_iso, text, title, details_str],
                )?;
                Ok(conn.last_insert_rowid())
            })
            .unwrap()
    }

    #[tokio::test]
    async fn commitment_review_validates_evidence_and_respects_manual_states() {
        let (store, dir) = temp_store();
        let now = Utc::now();
        let old_time = now - Duration::days(3);
        let new_time = now - Duration::days(1);

        let todo_open = "把接口文档发给前端";
        let todo_manual = "预约周三评审";
        let decision_old = "暂时先不接入缓存";

        let m1 = insert_voice_memory(
            &store,
            "iphone",
            "周一站会",
            "确认本周要发接口文档、约评审，暂时先不接入缓存",
            &json!({
                "my_todos": [todo_open, todo_manual],
                "decisions": [decision_old],
                "their_commitments": []
            }),
            old_time,
        );
        let m2 = insert_voice_memory(
            &store,
            "mac",
            "周三进展",
            "接口文档已经发给前端，另外决定开启 Redis 缓存",
            &json!({
                "my_todos": [],
                "decisions": [],
                "their_commitments": []
            }),
            new_time,
        );

        // Manually mark todo_manual in commitment_states
        let manual_key = hash_token(todo_manual)[..16].to_string();
        store
            .with_conn_mut(|conn| {
                conn.execute(
                    "INSERT INTO commitment_states(memory_id, category, item_key, done, updated_at, updated_by)
                     VALUES (?1, 'my_todos', ?2, 0, ?3, 'owner')",
                    params![m1, manual_key, to_iso(now)],
                )?;
                Ok(())
            })
            .unwrap();

        let m1_str = format!("m:{m1}");
        let m2_str = format!("m:{m2}");
        let provider = MockLlmProvider::with_fn("mock", move |msgs| {
            let user_msg = &msgs[1].content;
            // Manual item must never be sent to the LLM.
            assert!(!user_msg.contains(todo_manual));
            let parsed_items: Value = serde_json::from_str(
                user_msg
                    .strip_prefix("待核对事项：\n")
                    .unwrap()
                    .split("\n\n证据材料：")
                    .next()
                    .unwrap(),
            )
            .unwrap();
            let mut reviews = Vec::new();
            for item in parsed_items.as_array().unwrap() {
                let idx = item["item"].as_u64().unwrap();
                let text = item["text"].as_str().unwrap();
                if text == todo_open {
                    reviews.push(json!({
                        "item": idx,
                        "status": "completed",
                        "evidence_id": m2_str,
                        "reason": "周三进展明确提到已发送"
                    }));
                } else if text == decision_old {
                    reviews.push(json!({
                        "item": idx,
                        "status": "superseded",
                        "evidence_id": m2_str,
                        "reason": "已决定开启 Redis 缓存"
                    }));
                }
            }
            // Inject an invalid self-citation review to verify rejection
            reviews.push(json!({
                "item": 1,
                "status": "open",
                "evidence_id": m1_str,
                "reason": "invalid self ref"
            }));
            Ok(json!({ "reviews": reviews }).to_string())
        });

        let updated = review_commitments(&store, &provider).await.unwrap();
        assert_eq!(updated, 2);

        let rows = list_commitment_reviews(&store).unwrap();
        assert_eq!(rows.len(), 2);
        let todo_row = rows.iter().find(|r| r.category == "my_todos").unwrap();
        assert_eq!(todo_row.status, "completed");
        assert_eq!(todo_row.evidence_memory_id, format!("m:{m2}"));
        let dec_row = rows.iter().find(|r| r.category == "decisions").unwrap();
        assert_eq!(dec_row.status, "superseded");

        // Verify commitment_states remained untouched (still done=0 for manual item)
        let manual_done: i64 = store
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT done FROM commitment_states WHERE memory_id=?1 AND category='my_todos' AND item_key=?2",
                    params![m1, manual_key],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            })
            .unwrap();
        assert_eq!(manual_done, 0);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn commitment_review_rejects_older_or_missing_evidence() {
        let (store, dir) = temp_store();
        let now = Utc::now();
        let m_old = insert_voice_memory(
            &store,
            "iphone",
            "旧记录",
            "旧内容",
            &json!({}),
            now - Duration::days(5),
        );
        let m_mid = insert_voice_memory(
            &store,
            "iphone",
            "中记录",
            "提出待办",
            &json!({ "my_todos": ["提交报告"] }),
            now - Duration::days(2),
        );
        // Newer memory exists so m_mid becomes eligible, but LLM cites m_old or nonexistent m:99999.
        let _m_new = insert_voice_memory(
            &store,
            "iphone",
            "新记录",
            "其他聊天",
            &json!({}),
            now - Duration::days(1),
        );

        let provider = MockLlmProvider::fixed(
            "mock",
            json!({
                "reviews": [
                    { "item": 1, "status": "completed", "evidence_id": format!("m:{m_old}"), "reason": "older" },
                    { "item": 1, "status": "completed", "evidence_id": "m:99999", "reason": "missing" }
                ]
            })
            .to_string(),
        );
        let updated = review_commitments(&store, &provider).await.unwrap();
        assert_eq!(updated, 0);
        assert!(list_commitment_reviews(&store).unwrap().is_empty());

        let _ = m_mid;
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn recent_focus_synthesizes_and_validates_evidence() {
        let (store, dir) = temp_store();
        let now = Utc::now();
        let m1 = insert_voice_memory(
            &store,
            "iphone",
            "语音重构讨论",
            "推进音频拼接与自动核销",
            &json!({ "my_todos": ["完成 API 对接"] }),
            now - Duration::days(2),
        );
        // Add a project summary as cross-scene evidence
        store
            .with_conn_mut(|conn| {
                crate::project_organizer::ensure_project_summary_schema(conn)?;
                conn.execute(
                    "INSERT INTO project_summaries(
                        scope, project_id, summary, overview, progress_json, decisions_json,
                        handoff_context, covered_seq, covered_material_ids_json, source_set_json,
                        model_id, status, last_error, manual_notes, updated_at
                    ) VALUES (
                        'proj:memobaton', 'memobaton', '核心架构升级中', '', '[\"完成阶段一\"]', '[]',
                        '等待联调', 1, '[]', '[]', 'mock', 'ready', NULL, '', ?1
                    )",
                    [to_iso(now - Duration::days(1))],
                )?;
                Ok(())
            })
            .unwrap();

        let provider = MockLlmProvider::fixed(
            "mock",
            json!({
                "items": [
                    {
                        "title": "语音重构联调",
                        "summary": "音频拼接已完成，待完成 REST API 联调",
                        "project_id": "memobaton",
                        "blockers": ["等待前端联调"],
                        "next_steps": ["完成 API 对接"],
                        "evidence_ids": [format!("m:{m1}"), "p:proj:memobaton", "m:999999"]
                    },
                    {
                        "title": "无证据幻觉条目",
                        "summary": "会被过滤掉",
                        "evidence_ids": ["m:888888"]
                    }
                ]
            })
            .to_string(),
        );

        let count = review_recent_focus(&store, &provider).await.unwrap();
        assert_eq!(count, 1);

        let state = get_recent_focus(&store).unwrap();
        assert!(state.updated_at.is_some());
        assert_eq!(state.items.len(), 1);
        assert_eq!(state.items[0].title, "语音重构联调");
        assert_eq!(state.items[0].project_id.as_deref(), Some("memobaton"));
        assert_eq!(
            state.items[0].evidence_ids,
            vec![format!("m:{m1}"), "p:proj:memobaton".to_string()]
        );

        // Bad LLM response must NOT clobber existing state
        let bad_provider = MockLlmProvider::fixed("mock", "not json at all");
        assert!(review_recent_focus(&store, &bad_provider).await.is_err());
        assert_eq!(get_recent_focus(&store).unwrap().items.len(), 1);

        // First bad JSON followed by valid JSON succeeds via 1-shot format retry
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = std::sync::Arc::clone(&calls);
        let retry_provider = MockLlmProvider::with_fn("mock", move |msgs| {
            if calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Ok("{\"wrong_key\":[]}".into())
            } else {
                assert!(msgs.last().unwrap().content.contains("缺少 items 数组"));
                Ok(json!({
                    "items": [{
                        "title": "重试成功",
                        "summary": "格式修正后完成",
                        "evidence_ids": [format!("m:{m1}")]
                    }]
                })
                .to_string())
            }
        });
        assert_eq!(review_recent_focus(&store, &retry_provider).await.unwrap(), 1);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(get_recent_focus(&store).unwrap().items[0].title, "重试成功");

        let _ = std::fs::remove_dir_all(dir);
    }
}
