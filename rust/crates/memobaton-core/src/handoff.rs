//! Shared, model-independent project memory. Material, proposed facts, task
//! revisions and receipts have the same visibility on every transport.
use super::{
    generate_uuid_v4, hash_token, principal_snapshot, to_iso, Principal, Store, StoreError,
    TodoItem, KV_TODOS,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};

pub(super) const SCHEMA: &str = include_str!("handoff.sql");
pub const TURN_LIMIT: usize = 100_000;

/// Idempotently create soft-delete tracking tables for materials and memories.
pub fn ensure_soft_delete_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS material_deletions (
            material_id TEXT PRIMARY KEY,
            deleted_at TEXT NOT NULL,
            deleted_by TEXT NOT NULL,
            reason TEXT NOT NULL DEFAULT ''
        );
        CREATE TABLE IF NOT EXISTS memory_deletions (
            memory_id INTEGER PRIMARY KEY,
            deleted_at TEXT NOT NULL,
            deleted_by TEXT NOT NULL,
            reason TEXT NOT NULL DEFAULT ''
        );",
    )
}

/// Parse RFC3339 timestamp into UTC microseconds for indexed SQLite ordering.
pub fn parse_rfc3339_us(raw: &str) -> i64 {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc).timestamp_micros())
        .unwrap_or(i64::MIN)
}

pub(super) fn has_column(conn: &Connection, table: &str, col: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    for r in rows {
        if r? == col {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Idempotently add `effective_ts_us` column, backfill existing rows, and create
/// composite indexes for O(limit) recent-turn queries without TEMP B-TREE sorting.
pub fn ensure_recent_index_schema(conn: &Connection) -> rusqlite::Result<()> {
    if !projects::has_table(conn, "agent_materials")? {
        return Ok(());
    }
    if !has_column(conn, "agent_materials", "effective_ts_us")? {
        conn.execute(
            "ALTER TABLE agent_materials ADD COLUMN effective_ts_us INTEGER",
            [],
        )?;
    }
    if !has_column(conn, "agent_materials", "session_title")? {
        conn.execute(
            "ALTER TABLE agent_materials ADD COLUMN session_title TEXT",
            [],
        )?;
    }
    let pending: Vec<(String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, COALESCE(NULLIF(trim(occurred_at), ''), received_at)
             FROM agent_materials
             WHERE effective_ts_us IS NULL",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !pending.is_empty() {
        let mut upd =
            conn.prepare("UPDATE agent_materials SET effective_ts_us=?1 WHERE id=?2")?;
        for (id, raw_ts) in pending {
            upd.execute(params![parse_rfc3339_us(&raw_ts), id])?;
        }
    }
    // SQLite appends rowid ASC to ordinary indexes. Scan backwards to get both
    // timestamp and local insertion order DESC, including equal-millisecond bursts.
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS agent_materials_recent_scope_seq
            ON agent_materials(scope, effective_ts_us);
         CREATE INDEX IF NOT EXISTS agent_materials_recent_session_seq
            ON agent_materials(scope, session_id, effective_ts_us);
         CREATE INDEX IF NOT EXISTS agent_materials_recent_source_seq
            ON agent_materials(scope, source, effective_ts_us);
         DROP INDEX IF EXISTS agent_materials_recent_scope;
         DROP INDEX IF EXISTS agent_materials_recent_session;
         DROP INDEX IF EXISTS agent_materials_recent_source;",
    )
}

/// Idempotently create soft-delete, recent-index, and project management tables.
pub fn ensure_handoff_extras(conn: &Connection) -> rusqlite::Result<()> {
    ensure_soft_delete_schema(conn)?;
    ensure_recent_index_schema(conn)?;
    projects::ensure_project_schema(conn)
}

pub(super) fn is_material_deleted(db: &Connection, id: &str) -> Result<bool> {
    if !projects::has_table(db, "material_deletions")? {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM material_deletions WHERE material_id=?1)",
        [id],
        |r| r.get(0),
    )?)
}

pub(super) fn is_memory_deleted(db: &Connection, id: i64) -> Result<bool> {
    if !projects::has_table(db, "memory_deletions")? {
        return Ok(false);
    }
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=?1)",
        [id],
        |r| r.get(0),
    )?)
}
fn dialogue_text<'a>(turn: &'a Value, key: &str) -> Result<&'a str> {
    let value = turn[key].as_str().ok_or(Invalid("对话内容须为字符串"))?;
    if value.chars().count() > TURN_LIMIT {
        return Err(Invalid(
            "用户输入与公开回复各限 100000 字符，请分段并用独立消息 ID 上报",
        ));
    }
    Ok(value)
}
const LEGACY_BACKUP: &str = "core.todos.backup.v1";

#[derive(Debug)]
pub enum HandoffError {
    Invalid(&'static str),
    Forbidden,
    Conflict,
    Storage(StoreError),
}
use HandoffError::*;
type Result<T> = std::result::Result<T, HandoffError>;
impl From<rusqlite::Error> for HandoffError {
    fn from(e: rusqlite::Error) -> Self {
        Storage(e.into())
    }
}
impl From<StoreError> for HandoffError {
    fn from(e: StoreError) -> Self {
        Storage(e)
    }
}
fn corrupt() -> HandoffError {
    Storage(StoreError::Sqlite(
        "invalid persisted handoff record".into(),
    ))
}

fn text<'a>(v: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= 65536 => Ok(Some(s)),
        _ => Err(Invalid("预期长度受限的字符串")),
    }
}
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    text(v, key)?
        .filter(|s| !s.trim().is_empty())
        .ok_or(Invalid("缺少必填内容"))
}
fn identifier(s: &str) -> Result<&str> {
    if s.trim().is_empty() || s != s.trim() || s.len() > 256 || s.chars().any(char::is_control) {
        return Err(Invalid("无效标识"));
    }
    Ok(s)
}
fn timestamp(v: &Value, key: &str) -> Result<Option<String>> {
    text(v, key)?
        .map(|s| {
            DateTime::parse_from_rfc3339(s)
                .map(|d| {
                    d.with_timezone(&Utc)
                        .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
                })
                .map_err(|_| Invalid("时间须为 RFC3339"))
        })
        .transpose()
}

// Reject contradictory aliases or a batch containing several projects.
// Never infer that two project names refer to the same workspace.
fn project(args: &Value) -> Result<Option<String>> {
    let mut id = None;
    let mut include = |v: &Value| -> Result<()> {
        let key = match v {
            Value::String(s) => identifier(s)?.to_owned(),
            Value::Number(n) if n.is_u64() => n.to_string(),
            _ => return Err(Invalid("项目 ID 无效")),
        };
        if id.as_ref().is_some_and(|old| *old != key) {
            return Err(Invalid("项目不一致"));
        }
        id = Some(key);
        Ok(())
    };
    for v in std::iter::once(args)
        .chain(args.get("turn"))
        .chain(args["items"].as_array().into_iter().flatten())
    {
        // Until separate sensitive grants are implemented, do not silently
        // downgrade a restricted input to an ordinary project material.
        if v.get("sensitivity").is_some_and(|value| value != "normal") {
            return Err(Invalid("尚不支持受限敏感级别"));
        }
        for key in ["project_id", "entity_id", "project"] {
            if let Some(value) = v.get(key) {
                include(value)?;
            }
        }
        if let Some(entities) = v.get("entities") {
            for entity in entities.as_array().ok_or(Invalid("实体列表无效"))? {
                if entity["kind"] != "project" {
                    return Err(Invalid("仅支持明确的项目实体"));
                }
                include(&entity["id"])?;
            }
        }
    }
    Ok(id)
}

struct Access<'a> {
    principal: &'a Principal,
    source: String,
    scope: String,
    sources: Option<String>,
}
impl<'a> Access<'a> {
    fn new(p: &'a Principal, project: Option<&str>) -> Result<Self> {
        let scope = project
            .map(|id| format!("p:{id}"))
            .unwrap_or_else(|| format!("u:{}", p.id));
        let sources = if p.is_owner() {
            None
        } else {
            crate::access::normalize_allowed_sources(p.allowed_sources.clone())
                .map(|s| json!(s).to_string())
        };
        Ok(Self {
            principal: p,
            source: format!("agent:{}", p.id),
            scope,
            sources,
        })
    }
    fn with_feed_policy(&self) -> Self {
        let policy = crate::access::ReadPolicy::from_principal(self.principal);
        Self {
            principal: self.principal,
            source: self.source.clone(),
            scope: self.scope.clone(),
            sources: policy.allowed_sources.map(|s| json!(s).to_string()),
        }
    }
    fn project_id(&self) -> Option<&str> {
        self.scope.strip_prefix("p:")
    }
    pub(super) fn can_read_all_non_project(&self) -> bool {
        self.project_id().is_none() && self.principal.can_read_projects()
    }
    fn manages_non_project_todos(&self) -> bool {
        self.project_id().is_none() && self.principal.can_read_commitments()
    }
    pub(super) fn non_project_memory_denied(&self) -> bool {
        self.project_id().is_none() && !self.principal.can_read_projects()
    }
    fn can_see(&self, source: &str) -> bool {
        match &self.sources {
            None => true,
            Some(raw) => serde_json::from_str::<Vec<String>>(raw)
                .ok()
                .is_some_and(|list| list.iter().any(|s| s == source)),
        }
    }
    fn authorize(&self, tool: &str) -> Result<()> {
        let p = self.principal;
        if let Some(pid) = self.project_id() {
            if !p.allows_project(pid) {
                return Err(Forbidden);
            }
        }
        let ok = match tool {
            "memory_history" | "update_memory" | "revert_memory" | "delete_memory"
            | "restore_memory" => p.is_owner() && self.project_id().is_none(),
            "delete_material" | "restore_material" => p.is_owner(),
            "delete_fact" => p.is_owner() || (p.has_scope("delete:own") && p.can_read_projects()),
            "rename_project" => {
                self.project_id().is_some() && p.can_write_projects()
            }
            "merge_projects" => {
                self.project_id().is_none() && p.can_write_projects()
            }
            "list_commitments" | "set_commitment_done" => {
                self.project_id().is_none()
                    && p.can_read_commitments()
                    && (tool == "list_commitments" || p.can_write_commitments())
            }
            "revoke_connection" => p.is_owner() && self.project_id().is_none(),
            "list_sources" => {
                self.project_id().is_none()
                    && (p.is_owner() || p.scopes.iter().any(|s| s == "system:read"))
            }
            "confirm_fact" | "update_fact" => {
                p.can_read_projects()
                    && p.can_write_projects()
                    && (tool == "update_fact" || p.is_owner() || p.has_scope("review:manage"))
            }
            "report" => p.can_write_projects(),
            "create_todo" | "update_todo" => {
                p.can_write_commitments() && (tool != "update_todo" || p.can_read_commitments())
            }
            "voice_review_state" | "review_voice_summary" => {
                p.is_owner() && self.project_id().is_none()
            }
            "review_voice_todo" => p.is_owner(),
            "list_todos" => p.can_read_commitments(),
            "list_changes" => p.can_read_commitments() || p.can_read_projects(),
            "link_evidence" => p.can_read_projects() && p.can_write_projects(),
            "list_linked_evidence"
            | "list_agent_conversations"
            | "list_project_history"
            | "resolve_entity"
            | "query_facts"
            | "recall"
            | "get_evidence"
            | "get_handoff" => p.can_read_projects(),
            _ => return Err(Invalid("未知操作")),
        };
        if ok {
            Ok(())
        } else {
            Err(Forbidden)
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneShare {
    project_id: String,
    project_name: String,
    expected_summary: String,
    text: String,
    confirmed: bool,
}

impl Store {
    /// Personal console only. Never forward the request or its scene identity to report.
    pub fn share_scene(&self, p: &Principal, id: i64, input: SceneShare) -> Result<Value> {
        if !p.is_owner() {
            return Err(Forbidden);
        }
        if self.read_only {
            return Err(Storage(StoreError::ReadOnly));
        }
        let text = input.text.trim();
        if !input.confirmed || text.is_empty() || input.project_id.trim().is_empty() {
            return Err(Invalid("请确认项目和摘要"));
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if principal_snapshot(&tx, p.id)?.as_ref() != Some(p) || is_memory_deleted(&tx, id)? {
            return Err(Forbidden);
        }
        let pid = identifier(&input.project_id)?;
        let access = Access::new(p, Some(pid))?;
        access.authorize("report")?;
        let project = projects::get_project(&tx, p, pid)?.ok_or(Conflict)?;
        if project.status != "active" || project.display_name != input.project_name {
            return Err(Conflict);
        }
        let current: String = tx.query_row(
            "SELECT m.text FROM memories m WHERE m.id=? AND m.kind IN ('activity','conversation','summary','observation')
             AND coalesce(json_extract(m.details,'$.transcript_changed'),0)=0
             AND EXISTS(SELECT 1 FROM voice_evidence e JOIN segments s ON s.id=e.segment_id
                        WHERE e.memory_id=m.id AND s.source_id=m.source_id)
             AND NOT EXISTS(SELECT 1 FROM voice_evidence e JOIN voice_retry r ON r.segment_id=e.segment_id
                            WHERE e.memory_id=m.id)",
            [id], |row| row.get(0),
        ).optional()?.ok_or(Conflict)?;
        if current != input.expected_summary {
            return Err(Conflict);
        }
        ensure_handoff_extras(&tx)?;
        let receipt = write_record(&tx, &access, "report", &json!({
            "project_id": pid, "turn": {"source":"paraphrase", "user":text}
        }))?;
        tx.commit()?;
        Ok(json!({"ok":true,"project_id":pid,"material_id":receipt["id"],"duplicate":receipt["duplicate"]}))
    }
}

impl Store {
    pub fn handoff(&self, p: &Principal, tool: &str, args: &Value) -> Result<Value> {
        self.handoff_with_semantic(p, tool, args, None)
    }

    pub fn handoff_with_semantic(
        &self, p: &Principal, tool: &str, args: &Value,
        semantic: Option<&crate::semantic::SemanticEngine>,
    ) -> Result<Value> {
        if !args.is_object() {
            return Err(Invalid("参数必须是对象"));
        }
        let id = if tool == "merge_projects" {
            None
        } else {
            project(args)?
        };
        let mut a = Access::new(p, id.as_deref())?;
        a.authorize(tool)?;
        // Compute candidate IDs outside the SQLite write lock. The ordinary turn
        // query then rechecks the live grant, source, session, time and tombstones.
        let matches = if tool == "recall" && args["hybrid"] != false
            && (matches!(args["mode"].as_str(), Some("recent" | "user_inputs" | "dialogue"))
                || args.get("recent_turns").is_some())
        {
            self.turn_vector_matches(
                &a, semantic, text(args, "query")?.or(text(args, "q")?).unwrap_or(""),
                args["mode"] != "user_inputs", text(args, "agent")?, text(args, "source")?,
            )?
        } else {
            None
        };
        let write = matches!(
            tool,
            "revoke_connection"
                | "confirm_fact"
                | "update_fact"
                | "delete_fact"
                | "delete_memory"
                | "restore_memory"
                | "delete_material"
                | "restore_material"
                | "rename_project"
                | "merge_projects"
        ) || matches!(
            tool,
            "update_memory"
                | "revert_memory"
                | "set_commitment_done"
                | "review_voice_todo"
                | "review_voice_summary"
                | "link_evidence"
                | "report"
                | "create_todo"
                | "update_todo"
        );
        if write && self.read_only {
            return Err(Storage(StoreError::ReadOnly));
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(
            if write || (!self.read_only && tool == "list_todos") {
                TransactionBehavior::Immediate
            } else {
                TransactionBehavior::Deferred
            },
        )?;
        // Revalidate under the same SQLite snapshot so revocation or narrowing
        // between transport authentication and this operation is effective.
        if principal_snapshot(&tx, p.id)?.as_ref() != Some(p) {
            return Err(Forbidden);
        }
        if write {
            ensure_handoff_extras(&tx)?;
        }
        if tool == "report" {
            resolve_or_register_report_project(&tx, &mut a, args)?;
        }
        if tool.ends_with("_todo") || tool == "list_todos" {
            migrate_todos(&tx)?;
        }
        // Preserve the originating partition across a shared task edit.
        // Never infer a project from an unscoped request.
        if tool == "update_todo" && a.manages_non_project_todos() {
            a.scope = tx.query_row(
                "SELECT scope FROM agent_todos WHERE id=? AND (scope LIKE 'u:%' OR scope='legacy') ORDER BY version DESC LIMIT 1",
                [required(args, "id")?], |row| row.get(0),
            ).optional()?.ok_or(Forbidden)?;
        }
        let out = match tool {
            "voice_review_state" | "review_voice_summary" => {
                edits::review_summary(&tx, &a, tool, args)?
            }
            "memory_history" | "update_memory" | "revert_memory" => {
                edits::edit(&tx, &a, tool, args)?
            }
            "delete_memory" | "restore_memory" => delete_or_restore_memory(&tx, &a, tool, args)?,
            "delete_material" | "restore_material" => {
                delete_or_restore_material(&tx, &a, tool, args)?
            }
            "delete_fact" => delete_fact(&tx, &a, args)?,
            "rename_project" => {
                let pid = a.project_id().ok_or(Invalid("缺少项目 ID"))?;
                let display = text(args, "display_name")?
                    .or(text(args, "name")?)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or(Invalid("缺少项目新名称"))?;
                let proj = projects::update_project(&tx, a.principal, pid, Some(display), None, None)?;
                json!({"project": proj})
            }
            "merge_projects" => {
                let src = required(args, "source_project_id")?;
                let dst = required(args, "target_project_id")?;
                let receipt = projects::merge_projects(&tx, a.principal, src, dst)?;
                json!({"merge": receipt})
            }
            "list_commitments" | "set_commitment_done" => {
                let feed_a = a.with_feed_policy();
                edits::commitments(&tx, &feed_a, tool, args)?
            }
            "revoke_connection" => {
                if args["confirm"] != true {
                    return Err(Invalid("请先确认撤权"));
                }
                let id = args["token_id"].as_i64().ok_or(Invalid("缺少令牌编号"))?;
                let name = required(args, "name")?;
                principal_snapshot(&tx, id)?
                    .filter(|target| target.name == name && !target.can_admin())
                    .ok_or(Forbidden)?;
                let changed = crate::store::revoke_identity(&tx, id)?;
                json!({"revoked":changed==1})
            }
            "confirm_fact" | "update_fact" => edits::review(&tx, &a, tool, args)?,
            "list_sources" => {
                let feed_a = a.with_feed_policy();
                edits::sources(&tx, &feed_a, args)?
            }
            "review_voice_todo" => review_voice_todo(&tx,&a,args)?,
            "list_todos" => list_todos(&tx, &a, args, &self.audio_dir)?,
            "list_agent_conversations" | "list_project_history" | "resolve_entity" => {
                browse(&tx, &a, tool, args)?
            }
            "list_linked_evidence" => linked(&tx, &a, args)?,
            "link_evidence" => link(&tx, &a, args)?,
            "list_changes" => changes(&tx, &a, args)?,
            "get_evidence" => evidence(&tx, &a, required(args, "material_id")?)?,
            "get_handoff" => summary(&tx, &a, args)?,
            "query_facts" | "recall" => recall(&tx, &a, args, matches.as_deref())?,
            _ => write_record(&tx, &a, tool, args)?,
        };
        tx.commit()?;
        Ok(out)
    }

    /// Permanently delete all materials for an Agent conversation session (owner only).
    /// Also removes idempotency markers in `agent_changes` so the session can be re-reported cleanly.
    pub fn delete_agent_session(
        &self,
        p: &Principal,
        project_id: Option<&str>,
        agent: &str,
        session_id: Option<&str>,
        material_id: Option<&str>,
    ) -> Result<usize> {
        if !p.is_owner() {
            return Err(Forbidden);
        }
        if self.read_only {
            return Err(Storage(StoreError::ReadOnly));
        }
        let agent = agent.trim();
        let pid = project_id.map(str::trim).filter(|s| !s.is_empty());
        let sid = session_id.map(str::trim).filter(|s| !s.is_empty());
        let mid = material_id.map(str::trim).filter(|s| !s.is_empty());
        if agent.is_empty() || (sid.is_none() && mid.is_none()) {
            return Err(Invalid("缺少会话或记录标识"));
        }

        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if principal_snapshot(&tx, p.id)?.as_ref() != Some(p) {
            return Err(Forbidden);
        }
        if !projects::has_table(&tx, "agent_materials")? {
            tx.commit()?;
            return Ok(0);
        }

        let matched: Vec<(String, String)> = match (pid, sid, mid) {
            (Some(project), Some(session), _) => {
                let scope = format!("p:{project}");
                let mut stmt = tx.prepare(
                    "SELECT id, scope FROM agent_materials WHERE scope=?1 AND source=?2 AND session_id=?3",
                )?;
                let rows = stmt.query_map(params![scope, agent, session], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            }
            (Some(project), None, Some(mat_id)) => {
                let scope = format!("p:{project}");
                let mut stmt = tx.prepare(
                    "SELECT id, scope FROM agent_materials WHERE scope=?1 AND source=?2 AND id=?3",
                )?;
                let rows = stmt.query_map(params![scope, agent, mat_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            }
            (None, Some(session), _) => {
                let mut stmt = tx.prepare(
                    "SELECT id, scope FROM agent_materials WHERE substr(scope,1,2)='u:' AND source=?1 AND session_id=?2",
                )?;
                let rows = stmt.query_map(params![agent, session], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            }
            (None, None, Some(mat_id)) => {
                let mut stmt = tx.prepare(
                    "SELECT id, scope FROM agent_materials WHERE substr(scope,1,2)='u:' AND source=?1 AND id=?2",
                )?;
                let rows = stmt.query_map(params![agent, mat_id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            }
            (_, None, None) => unreachable!(),
        };

        if matched.is_empty() {
            tx.commit()?;
            return Ok(0);
        }

        let has_fact_edits = projects::has_table(&tx, "agent_fact_edits")?;
        let has_mat_del = projects::has_table(&tx, "material_deletions")?;
        let has_sem = projects::has_table(&tx, "semantic_vectors")?;
        let has_summaries = projects::has_table(&tx, "project_summaries")?;
        let mut affected_project_scopes = std::collections::BTreeSet::new();

        for (id, scope) in &matched {
            if scope.starts_with("p:") {
                affected_project_scopes.insert(scope.clone());
            }
            if has_fact_edits {
                tx.execute(
                    "DELETE FROM agent_fact_edits WHERE fact_id IN (SELECT id FROM agent_facts WHERE material_id=?1)",
                    [id],
                )?;
            }
            tx.execute("DELETE FROM agent_facts WHERE material_id=?1", [id])?;
            tx.execute(
                "DELETE FROM agent_evidence_links WHERE (src_kind='material' AND src_id=?1) OR (dst_kind='material' AND dst_id=?1)",
                [id],
            )?;
            if has_mat_del {
                tx.execute("DELETE FROM material_deletions WHERE material_id=?1", [id])?;
            }
            tx.execute("DELETE FROM agent_changes WHERE record_id=?1", [id])?;
            if has_sem {
                tx.execute(
                    "DELETE FROM semantic_vectors WHERE kind='material' AND ref_id=?1",
                    [id],
                )?;
            }
            crate::center_sync::record_tombstone_tx(&tx, "material", id)?;
            tx.execute("DELETE FROM agent_materials WHERE id=?1", [id])?;
        }

        if has_summaries && !affected_project_scopes.is_empty() {
            let now = to_iso(Utc::now());
            for scope in affected_project_scopes {
                tx.execute(
                    "UPDATE project_summaries SET
                        summary='', overview='', progress_json='[]', decisions_json='[]',
                        handoff_context='', covered_seq=0, covered_material_ids_json='[]',
                        source_set_json='[]', status='stale', last_error=NULL, updated_at=?1
                     WHERE scope=?2",
                    params![now, scope],
                )?;
            }
        }

        let deleted = matched.len();
        tx.commit()?;
        Ok(deleted)
    }
}

// The original KV has no trustworthy author or project. Preserve an exact
// pre-migration snapshot and only expose these rows to the local owner.
// A failed decode, duplicate id or failed verification rolls back all rows.
fn migrate_todos(db: &Connection) -> Result<()> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM app_kv WHERE key=?", [KV_TODOS], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(raw) = raw else { return Ok(()) };
    let rows: Vec<TodoItem> = serde_json::from_str(&raw).map_err(|_| corrupt())?;
    db.execute("INSERT INTO app_kv(key,value,updated_at) SELECT ?,value,updated_at FROM app_kv WHERE key=?",
        params![LEGACY_BACKUP,KV_TODOS])?;
    let copy: String = db.query_row(
        "SELECT value FROM app_kv WHERE key=?",
        [LEGACY_BACKUP],
        |r| r.get(0),
    )?;
    if copy != raw {
        return Err(corrupt());
    }
    for row in rows {
        if row.id.is_empty() || row.title.trim().is_empty() {
            return Err(corrupt());
        }
        save_todo(db, &row, 1, "legacy", "local", None)?;
        let stored: String = db.query_row(
            "SELECT item FROM agent_todos WHERE id=? AND version=1",
            [&row.id],
            |r| r.get(0),
        )?;
        if stored != json!(row).to_string() {
            return Err(corrupt());
        }
    }
    db.execute("DELETE FROM app_kv WHERE key=?", [KV_TODOS])?;
    Ok(())
}

fn save_todo(
    db: &Connection,
    t: &TodoItem,
    version: i64,
    scope: &str,
    source: &str,
    material: Option<&str>,
) -> Result<()> {
    db.execute(
        "INSERT INTO agent_todos(id,version,scope,source,material_id,item) VALUES (?,?,?,?,?,?)",
        params![t.id, version, scope, source, material, json!(t).to_string()],
    )?;
    Ok(())
}
fn new_todo(title: &str, due: Option<&str>, notes: Option<&str>, at: &str) -> TodoItem {
    TodoItem {
        id: format!("todo_{}", generate_uuid_v4()),
        title: title.trim().into(),
        due: due.map(String::from),
        notes: notes.map(String::from),
        status: "open".into(),
        created_at: at.into(),
        updated_at: at.into(),
    }
}
fn store_error(e: HandoffError) -> StoreError {
    match e {
        Storage(e) => e,
        _ => StoreError::Sqlite("invalid local todo".into()),
    }
}
impl Store {
    /// Local unscoped data only. Network surfaces must use handoff().
    pub fn list_todos(
        &self,
        status: Option<&str>,
    ) -> std::result::Result<Vec<TodoItem>, StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        migrate_todos(&tx).map_err(store_error)?;
        let mut out = Vec::new();
        {
            let mut stmt =
                tx.prepare("SELECT item FROM agent_todos WHERE scope='legacy' ORDER BY rowid")?;
            for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                let todo: TodoItem =
                    serde_json::from_str(&row?).map_err(|_| store_error(corrupt()))?;
                if status.is_none_or(|s| s.is_empty() || s == "all" || s == todo.status) {
                    out.push(todo);
                }
            }
        }
        tx.commit()?;
        Ok(out)
    }
    pub fn create_todo(
        &self,
        title: &str,
        due: Option<&str>,
        notes: Option<&str>,
    ) -> std::result::Result<TodoItem, StoreError> {
        if self.read_only {
            return Err(StoreError::ReadOnly);
        }
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        migrate_todos(&tx).map_err(store_error)?;
        let todo = new_todo(title, due, notes, &to_iso(Utc::now()));
        save_todo(&tx, &todo, 1, "legacy", "local", None).map_err(store_error)?;
        tx.commit()?;
        Ok(todo)
    }
}

fn write_record(db: &Connection, a: &Access, tool: &str, args: &Value) -> Result<Value> {
    let session = text(args, "session_id")?.unwrap_or("");
    if !session.is_empty() {
        identifier(session)?;
    }
    let msg = text(args, "message_id")?
        .or(text(&args["turn"], "id")?)
        .map(identifier)
        .transpose()?;
    if tool == "report"
        && ["reasoning", "thinking", "analysis", "chain_of_thought"]
            .iter()
            .any(|k| args.get(k).is_some())
    {
        return Err(Invalid("请仅提交公开回复"));
    }
    if let Some(t) = args.get("turn") {
        if !t.as_object().is_some_and(|obj| {
            obj.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "source"
                        | "user"
                        | "reply"
                        | "id"
                        | "project_id"
                        | "project"
                        | "entity_id"
                        | "entities"
                        | "sensitivity"
                )
            })
        }) {
            return Err(Invalid("turn 只接受用户输入与对用户的回复及来源标记"));
        }
    }
    // Policy refresh does not change the message identity.
    let mut payload = args.clone();
    payload
        .as_object_mut()
        .ok_or(Invalid("参数必须是对象"))?
        .remove("known_policy_version");
    let digest = hash_token(&payload.to_string());
    // Reports also support content-addressed retries of the original items[]
    // format. A title alone does not identify a task.
    let key = msg
        .map(|s| format!("id:{s}"))
        .or_else(|| (tool == "report").then(|| format!("body:{digest}")));
    let old: Option<(String, i64, String)> = db
        .query_row(
            "SELECT record_id,version,digest FROM agent_changes
         WHERE scope=? AND source=? AND operation=? AND session_id=? AND message_id=?",
            params![a.scope, a.source, tool, session, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let duplicate = old.is_some();
    let now = to_iso(Utc::now());
    let (id, version) = if let Some((id, version, original)) = old {
        if digest != original {
            return Err(Conflict);
        }
        // Older builds hashed the full request but dropped turn.reply. Only
        // an identical replay by the same identity can restore that text.
        if tool == "report" && args["turn"].get("reply").is_some() {
            let reply = dialogue_text(&args["turn"], "reply")?;
            let repaired = db.execute(
                "UPDATE agent_materials SET turn=json_set(turn,'$.reply',?1)
                WHERE id=?2 AND scope=?3 AND source=?4 AND turn IS NOT NULL
                AND json_type(turn,'$.reply') IS NULL AND json_extract(turn,'$.user')=?5",
                params![
                    reply,
                    id,
                    a.scope,
                    a.source,
                    dialogue_text(&args["turn"], "user")?
                ],
            )?;
            if repaired == 1 {
                db.execute("INSERT INTO agent_changes(cursor,scope,source,operation,record_id,version,session_id,digest,at)
                    VALUES(?,?,?,'report',?,2,?,?,?)",params![generate_uuid_v4(),a.scope,a.source,id,session,digest,now])?;
            }
        }
        (id, version)
    } else {
        let (id, version) = if tool == "report" {
            (report(db, a, args, session, msg, &now)?, 1)
        } else {
            write_todo(db, a, tool, args, &now)?
        };
        db.execute("INSERT INTO agent_changes(cursor,scope,source,operation,record_id,version,session_id,message_id,digest,at)
            VALUES (?,?,?,?,?,?,?,?,?,?)",
            params![generate_uuid_v4(),a.scope,a.source,tool,id,version,session,key,digest,now])?;
        (id, version)
    };
    // A receipt confirms only the caller's submission. A write-only client
    // must never get evidence, linked records or task content via retries.
    let mut out = match tool {
        "report" if !a.principal.can_read_projects() => {
            json!({"id":id,"material_id":id,"source":a.source})
        }
        "report" => {
            let mut material = evidence(db, a, &id)?;
            material["id"] = json!(id);
            material
        }
        _ if !a.principal.can_read_commitments() => {
            json!({"todo":{"id":id,"version":version}})
        }
        _ => {
            let todo = todo_by_id(db, a, &id, Some(version))?;
            json!({"todo":todo})
        }
    };
    out["duplicate"] = json!(duplicate);
    out["ok"] = json!(true);
    if tool == "report" {
        out["project_id"] = json!(a.project_id());
    }
    Ok(out)
}

fn derive_project_from_report_args(
    repo: Option<&str>,
    workspace_path: Option<&str>,
    project_name: Option<&str>,
) -> Option<(String, String)> {
    let clean_name = project_name
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control));

    if let Some(raw_repo) = repo {
        let norm = projects::normalize_repo_fingerprint(raw_repo);
        if !norm.is_empty() {
            if let Some(leaf) = norm
                .rsplit('/')
                .next()
                .map(|s| s.strip_suffix(".git").unwrap_or(s).trim())
                .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            {
                return Some((leaf.to_lowercase(), clean_name.unwrap_or(leaf).to_string()));
            }
        }
    }

    if let Some(raw_ws) = workspace_path {
        let norm = projects::normalize_workspace_path(raw_ws);
        if !norm.is_empty() {
            let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
            let is_windows_user_home = segs.len() == 3
                && segs[0].len() == 2
                && segs[0].ends_with(':')
                && segs[1].eq_ignore_ascii_case("users");
            let is_unix_user_home = segs.len() == 2
                && (segs[0].eq_ignore_ascii_case("users") || segs[0].eq_ignore_ascii_case("home"));
            if segs.len() >= 2 && !is_unix_user_home && !is_windows_user_home {
                let leaf = segs[segs.len() - 1].trim();
                let leaf_lower = leaf.to_ascii_lowercase();
                let generic = matches!(
                    leaf_lower.as_str(),
                    "desktop" | "documents" | "downloads" | "tmp" | "temp" | "users" | "home" | "root"
                );
                if !generic && !leaf.is_empty() && leaf.len() <= 256 && !leaf.chars().any(char::is_control) {
                    let id = if leaf.is_ascii() {
                        leaf.to_lowercase()
                    } else {
                        leaf.to_string()
                    };
                    return Some((id, clean_name.unwrap_or(leaf).to_string()));
                }
            }
        }
    }

    clean_name.map(|n| (n.to_string(), n.to_string()))
}

fn resolve_or_register_report_project(
    db: &Connection,
    a: &mut Access,
    args: &Value,
) -> Result<()> {
    let repo = text(args, "repo")?.map(str::trim).filter(|s| !s.is_empty());
    let workspace_path = text(args, "workspace_path")?
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let project_name = text(args, "project_name")?
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let device_id = text(args, "device_id")?.map(str::trim).unwrap_or("");
    let mut derived_display = project_name.map(str::to_owned);

    let has_meta = repo.is_some() || workspace_path.is_some() || project_name.is_some();
    if !has_meta {
        return Ok(());
    }

    if a.project_id().is_none() {
        let matched = if a.principal.can_read_projects() {
            let pq = projects::ProjectQuery {
                project_id: None,
                name: project_name.map(str::to_owned),
                repo: repo.map(str::to_owned),
                workspace_path: workspace_path.map(str::to_owned),
                device_id: if device_id.is_empty() {
                    None
                } else {
                    Some(device_id.to_owned())
                },
            };
            let res = projects::resolve_project(db, a.principal, &pq)?;
            if res.status == "matched" {
                res.project.map(|proj| proj.id)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(pid) = matched {
            a.scope = format!("p:{pid}");
        } else if let Some((pid, disp)) =
            derive_project_from_report_args(repo, workspace_path, project_name)
        {
            a.scope = format!("p:{pid}");
            if derived_display.is_none() {
                derived_display = Some(disp);
            }
        }
    }

    if let Some(pid) = a.project_id().map(str::to_owned) {
        if !a.principal.allows_project(&pid) {
            return Err(Forbidden);
        }
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1)",
                [&pid],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !exists {
            let disp = derived_display.as_deref().unwrap_or(&pid);
            let _ = projects::upsert_project(db, a.principal, &pid, disp, None, None);
        }
        if let Some(r) = repo {
            let _ = projects::add_binding(db, a.principal, &pid, "repo", r, "", false);
        }
        if let Some(ws) = workspace_path {
            let _ = projects::add_binding(db, a.principal, &pid, "workspace", ws, device_id, false);
        }
    }
    Ok(())
}

fn report(
    db: &Connection,
    a: &Access,
    args: &Value,
    session: &str,
    msg: Option<&str>,
    now: &str,
) -> Result<String> {
    let id = format!("mat:{}", generate_uuid_v4());
    let occurred = timestamp(args, "occurred_at")?;
    let mut turn = None;
    if let Some(t) = args.get("turn") {
        let source = match text(t, "source")? {
            Some(s) => s,
            None => "original",
        };
        if !matches!(source, "original" | "paraphrase") {
            return Err(Invalid("原话或转述标记无效"));
        }
        let user = dialogue_text(t, "user")?;
        if user.trim().is_empty() {
            return Err(Invalid("缺少用户输入"));
        }
        let mut record = json!({"source":source,"user":user,"id":text(t,"id")?});
        if t.get("reply").is_some() {
            record["reply"] = json!(dialogue_text(t, "reply")?);
        }
        turn = Some(record.to_string());
    }
    let description = text(args, "source")?;
    let session_title = text(args, "session_title")?
        .or(text(args, "title")?)
        .and_then(|s| preview_text(s, 160));
    let eff_ts = parse_rfc3339_us(occurred.as_deref().unwrap_or(now));
    let has_eff = has_column(db, "agent_materials", "effective_ts_us")?;
    let has_title = has_column(db, "agent_materials", "session_title")?;
    if has_eff && has_title {
        db.execute(
            "INSERT INTO agent_materials(id,scope,source,description,session_id,message_id,turn,occurred_at,received_at,effective_ts_us,session_title)
             VALUES (?,?,?,?,?,?,?,?,?,?,?)",
            params![id, a.scope, a.source, description, session, msg, turn, occurred, now, eff_ts, session_title],
        )?;
    } else if has_eff {
        db.execute(
            "INSERT INTO agent_materials(id,scope,source,description,session_id,message_id,turn,occurred_at,received_at,effective_ts_us)
             VALUES (?,?,?,?,?,?,?,?,?,?)",
            params![id, a.scope, a.source, description, session, msg, turn, occurred, now, eff_ts],
        )?;
    } else {
        db.execute(
            "INSERT INTO agent_materials(id,scope,source,description,session_id,message_id,turn,occurred_at,received_at)
             VALUES (?,?,?,?,?,?,?,?,?)",
            params![id, a.scope, a.source, description, session, msg, turn, occurred, now],
        )?;
    }
    let mut items = match args.get("items") {
        Some(v) => v.as_array().ok_or(Invalid("items 必须是数组"))?.clone(),
        None => Vec::new(),
    };
    if items.len() > 200 {
        return Err(Invalid("上报条数过多"));
    }
    if let Some(s) = text(args, "text")? {
        items.push(json!({"type":"observation","statement":s}));
    }
    if items.is_empty() && turn.is_none() {
        return Err(Invalid("缺少原始输入或事实"));
    }
    for item in items {
        let kind = required(&item, "type")?;
        if !matches!(
            kind,
            "decision" | "progress" | "next" | "suggestion" | "observation" | "goal" | "blocker"
        ) {
            return Err(Invalid("无效事实类型，请用 create_todo 创建待办"));
        }
        let topic = text(&item, "topic_key")?.unwrap_or("");
        if !topic.is_empty() {
            identifier(topic)?;
        }
        let condition = text(&item, "condition")?.unwrap_or("");
        let at = timestamp(&item, "event_at")?.or_else(|| occurred.clone());
        db.execute("INSERT INTO agent_facts(id,material_id,type,topic_key,condition_key,statement,event_at)
            VALUES (?,?,?,?,?,?,?)",params![format!("fact:{}",generate_uuid_v4()),id,kind,topic,condition,
                required(&item,"statement")?,at])?;
    }
    Ok(id)
}

fn visible_material(db: &Connection, a: &Access, id: &str) -> Result<bool> {
    if !a.principal.can_read_memories() || a.non_project_memory_denied() {
        return Ok(false);
    }
    if is_material_deleted(db, id)? {
        return Ok(false);
    }
    if a.can_read_all_non_project() {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_materials WHERE id=?1 AND substr(scope,1,2)='u:'
            AND (?2 IS NULL OR source IN (SELECT value FROM json_each(?2))))",
            params![id, a.sources],
            |r| r.get(0),
        )?)
    } else {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_materials WHERE id=?1 AND scope=?2
            AND (?3 IS NULL OR source IN (SELECT value FROM json_each(?3))))",
            params![id, a.scope, a.sources],
            |r| r.get(0),
        )?)
    }
}

// A material has one project, one authenticated source, and a single read
// category. Mixing tasks into a report is rejected to preserve this invariant.
fn evidence(db: &Connection, a: &Access, id: &str) -> Result<Value> {
    if a.non_project_memory_denied() || is_material_deleted(db, id)? {
        return Err(Forbidden);
    }
    let scope_sql = if a.can_read_all_non_project() {
        "(?2 IS NOT NULL AND substr(scope,1,2)='u:')"
    } else {
        "scope=?2"
    };
    let has_title = has_column(db, "agent_materials", "session_title")?;
    let title_sel = if has_title {
        ", NULLIF(trim(session_title), '')"
    } else {
        ", NULL"
    };
    let sql = format!(
        "SELECT source,description,session_id,message_id,turn,occurred_at,received_at{title_sel}
         FROM agent_materials WHERE id=?1 AND {scope_sql} AND (?3 IS NULL OR source IN (SELECT value FROM json_each(?3)))"
    );
    let mut out=db.query_row(&sql,
        params![id,a.scope,a.sources],|r|{
            let mut obj = json!({"material_id":id,"project_id":a.project_id(),"source":r.get::<_,String>(0)?,
                "source_description":r.get::<_,Option<String>>(1)?,"session_id":r.get::<_,String>(2)?,
                "message_id":r.get::<_,Option<String>>(3)?,"turn":r.get::<_,Option<String>>(4)?,
                "occurred_at":r.get::<_,Option<String>>(5)?,"received_at":r.get::<_,String>(6)?});
            if let Some(title) = r.get::<_, Option<String>>(7)? {
                obj["session_title"] = json!(title);
            }
            Ok(obj)
        }).optional()?.ok_or(Forbidden)?;
    if let Some(turn) = out["turn"].as_str() {
        out["turn"] = serde_json::from_str(turn).map_err(|_| corrupt())?;
    }
    let mut stmt=db.prepare("SELECT f.id,f.material_id,f.type,f.topic_key,f.condition_key,f.statement,f.event_at,m.source,f.state,f.version,f.reported_statement
        FROM agent_current_facts f JOIN agent_materials m ON m.id=f.material_id WHERE f.material_id=? ORDER BY f.ordinal")?;
    let items = stmt
        .query_map([id], fact)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    out["fact_ids"] = Value::Array(items.iter().map(|i| i["id"].clone()).collect());
    out["items"] = Value::Array(items);
    Ok(out)
}

fn fact(row: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    let statement: String = row.get(5)?;
    Ok(
        json!({"id":row.get::<_,String>(0)?,"material_id":row.get::<_,String>(1)?,
        "type":row.get::<_,String>(2)?,"topic_key":row.get::<_,String>(3)?,
        "condition":row.get::<_,String>(4)?,"statement":statement,"text":statement,
        "event_at":row.get::<_,Option<String>>(6)?,"source":row.get::<_,String>(7)?,
        "state":row.get::<_,String>(8)?,"version":row.get::<_,i64>(9)?,"reported_statement":row.get::<_,String>(10)?,"origin":"agent_reported"}),
    )
}

fn write_todo(
    db: &Connection,
    a: &Access,
    tool: &str,
    args: &Value,
    now: &str,
) -> Result<(String, i64)> {
    let material = text(args, "material_id")?;
    if let Some(id) = material {
        if !visible_material(db, a, id)? {
            return Err(Forbidden);
        }
    }
    // Receipts have already been replayed. Gate only new submissions, using
    // the same server-issued device identity as the global Agent switch.
    if tool == "create_todo" && !a.principal.is_owner()
        && !super::todo_source_enabled(db, super::KV_TODO_AGENT)?
    {
        let via: Option<String> = db.query_row(
            "SELECT via FROM tokens WHERE id=?", [a.principal.id], |row| row.get(0),
        )?;
        if !super::device_grant(a.principal, via.as_deref()) {
            return Err(Invalid("此记忆中心已关闭 Agent 推送待办"));
        }
    }
    let (todo, version) = if tool == "create_todo" {
        (
            new_todo(
                required(args, "title")?,
                text(args, "due")?,
                text(args, "notes")?,
                now,
            ),
            1,
        )
    } else {
        let prev = todo_by_id(db, a, required(args, "id")?, None)?;
        let version = prev["version"].as_i64().ok_or_else(corrupt)?;
        let expected = args["version"]
            .as_i64()
            .ok_or(Invalid("缺少当前待办版本"))?;
        if expected != version {
            return Err(Conflict);
        }
        let mut t: TodoItem = serde_json::from_value(prev).map_err(|_| corrupt())?;
        let has_status = args.get("status").is_some_and(|v| !v.is_null());
        let has_title = args.get("title").is_some();
        let has_due = args.get("due").is_some();
        let has_notes = args.get("notes").is_some();
        if !has_status && !has_title && !has_due && !has_notes {
            return Err(Invalid("缺少待更新字段"));
        }
        if has_status {
            let state = required(args, "status")?;
            if !matches!(state, "open" | "done") {
                return Err(Invalid("状态必须为 open 或 done"));
            }
            t.status = state.into();
        }
        if has_title {
            let new_title = text(args, "title")?
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or(Invalid("待办标题不能为空"))?;
            if new_title.chars().count() > 500 {
                return Err(Invalid("待办标题过长"));
            }
            t.title = new_title.into();
        }
        if has_due {
            match args.get("due") {
                Some(Value::Null) => t.due = None,
                Some(Value::String(s)) => {
                    if s.len() > 65536 {
                        return Err(Invalid("预期长度受限的字符串"));
                    }
                    let trimmed = s.trim();
                    t.due = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.into())
                    };
                }
                _ => return Err(Invalid("截止时间无效")),
            }
        }
        if let Some(notes) = text(args, "notes")? {
            t.notes = Some(notes.into());
        }
        t.updated_at = now.into();
        (t, version + 1)
    };
    save_todo(db, &todo, version, &a.scope, &a.source, material)?;
    // Only a personal review can clear a warning. Project agents may
    // independently change the task without seeing its recording provenance.
    if tool == "update_todo" && a.principal.all_projects() && args["title"].is_string() {
        db.execute("DELETE FROM voice_todo_rechecks WHERE todo_id=?", [&todo.id])?;
    }
    Ok((todo.id, version))
}

// A task revision can carry notes from its predecessors. Require access to
// every contributing source; redact evidence links independently on reads.
fn visible_todo(db: &Connection, a: &Access, id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM agent_todos WHERE id=? AND ?2 IS NOT NULL
       AND source NOT IN (SELECT value FROM json_each(?2)))",
        params![id, a.sources],
        |r| r.get(0),
    )?)
}
fn decode_todo(db: &Connection, a: &Access, row: &rusqlite::Row<'_>) -> Result<Value> {
    let t: TodoItem = serde_json::from_str(&row.get::<_, String>(0)?).map_err(|_| corrupt())?;
    let mut out = json!(t);
    out["version"] = json!(row.get::<_, i64>(1)?);
    out["source"] = json!(row.get::<_, String>(2)?);
    out["project_id"] = json!(a.project_id());
    if let Some(material) = row.get::<_, Option<String>>(3)? {
        if visible_material(db, a, &material)? {
            out["material_id"] = json!(material);
        }
    }
    let created_mat: Option<String> = db
        .query_row(
            "SELECT material_id FROM agent_todos WHERE id=?1 AND scope=?2 AND version=1 LIMIT 1",
            params![t.id, a.scope],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if let Some(cm) = created_mat {
        if visible_material(db, a, &cm)? {
            out["created_material_id"] = json!(cm);
        }
    }
    let result_mat: Option<String> = db
        .query_row(
            "SELECT material_id FROM agent_todos WHERE id=?1 AND scope=?2 AND version>1 AND material_id IS NOT NULL ORDER BY version DESC LIMIT 1",
            params![t.id, a.scope],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    if let Some(rm) = result_mat {
        if visible_material(db, a, &rm)? {
            out["result_material_id"] = json!(rm);
        }
    }
    Ok(out)
}
fn todo_by_id(db: &Connection, a: &Access, id: &str, version: Option<i64>) -> Result<Value> {
    let mut stmt = db.prepare(
        "SELECT item,version,source,material_id FROM agent_todos
      WHERE id=? AND scope=? AND (?3 IS NULL OR version=?3) ORDER BY version DESC LIMIT 1",
    )?;
    let mut rows = stmt.query(params![id, a.scope, version])?;
    let row = rows.next()?.ok_or(Forbidden)?;
    if !visible_todo(db, a, id)? {
        return Err(Forbidden);
    }
    decode_todo(db, a, row)
}

// Suggestions remain projections of the current evidence. Only personal
// sessions can promote one into the normal, revisioned todo collection.
fn voice_suggestions(
    db: &Connection,
    a: &Access,
    audio_dir: Option<&std::path::Path>,
) -> Result<Vec<Value>> {
    let policy = crate::access::ReadPolicy::from_principal(a.principal);
    if !a.principal.all_projects()
        || !policy.can_read_transcripts
        || policy.allowed_sources.is_some()
        || a.project_id().is_some()
        || !projects::has_table(db, "voice_todo_reviews")?
        || !super::todo_source_enabled(db, super::KV_TODO_VOICE)?
    {
        return Ok(vec![]);
    }
    // Never suggest creating an already open non-project task a second time.
    let mut open = db.prepare("SELECT trim(json_extract(t.item,'$.title')) FROM agent_todos t
        WHERE t.scope NOT LIKE 'p:%' AND t.version=(SELECT max(version) FROM agent_todos WHERE id=t.id)
          AND json_extract(t.item,'$.status')='open'")?;
    let titles = open
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
    let mut q=db.prepare("SELECT m.id,j.value,s.name,m.covers_from,v.id,v.text,
        (SELECT count(*) FROM json_each(m.details,'$.my_todo_evidence') WHERE value=v.id),
        v.speaker_label,v.speaker_confirmed,a.id,a.path,
        round(max(0,(julianday(v.started_at)-julianday(a.started_at))*86400),3)
        FROM memories m JOIN sources s ON s.id=m.source_id
        JOIN json_each(CASE WHEN json_valid(m.details) THEN m.details ELSE '{}' END,'$.my_todos') j
        JOIN voice_evidence e ON e.memory_id=m.id
        JOIN segments v ON v.id=e.segment_id
        LEFT JOIN audio a ON a.id=v.audio_id
        WHERE CASE WHEN json_valid(m.details) AND typeof(j.key)='integer'
            THEN json_extract(m.details,'$.my_todo_evidence['||j.key||']') END=v.id
          AND (v.speaker_label='我' OR (coalesce(v.speaker_label,'')='' AND v.speaker='me'))
          AND j.type='text' AND length(trim(j.value)) BETWEEN 1 AND 500
          AND NOT EXISTS(SELECT 1 FROM memory_deletions WHERE memory_id=m.id)
          AND NOT EXISTS(SELECT 1 FROM voice_evidence ve JOIN voice_retry vr USING(segment_id) WHERE ve.memory_id=m.id)
        ORDER BY m.covers_from DESC,m.id DESC")?;
    let mut seen=db.prepare("SELECT EXISTS(SELECT 1 FROM voice_todo_reviews WHERE memory_id=?1 AND item_key IN (?2,?4))
        OR EXISTS(SELECT 1 FROM commitment_states WHERE memory_id=?1 AND category='my_todos' AND item_key=?3 AND done=1)")?;
    let mut items = vec![];
    let mut rows = q.query([])?;
    while let Some(row) = rows.next()? {
        let mid: i64 = row.get(0)?;
        let title: String = row.get(1)?;
        if titles.contains(title.trim()) {
            continue;
        }
        let sid: i64 = row.get(4)?;
        let key = hash_token(&title);
        let quote: String = row.get(5)?;
        // A single task grounded in the same utterance can be reworded on refresh.
        // Several tasks on one line still require separate decisions.
        let anchor =
            (row.get::<_, i64>(6)? == 1).then(|| hash_token(&json!([sid, quote]).to_string()));
        if seen.query_row(params![mid, key, &key[..16], anchor], |r| {
            r.get::<_, bool>(0)
        })? {
            continue;
        }
        let label: Option<String> = row.get(7)?;
        let confirmed: bool = row.get(8)?;
        let id = hash_token(&json!([mid, sid, key, quote, label, confirmed]).to_string());
        let path: Option<String> = row.get(10)?;
        let playable = audio_dir.zip(path.as_deref()).is_some_and(|(dir, path)| {
            matches!(
                crate::store::resolve_safe_audio_path(dir, path),
                Ok(Some(_))
            )
        });
        items.push(json!({"id":id,"origin":"voice","title":title,"memory_id":format!("m:{mid}"),"segment_id":sid,
            "source":row.get::<_,String>(2)?,"time":row.get::<_,Option<String>>(3)?,"quote":quote,
            "speaker_label":label,"speaker_confirmed":confirmed,"has_audio":playable,
            "audio_id":row.get::<_,Option<i64>>(9)?,"start_seconds":row.get::<_,Option<f64>>(11)?}));
    }
    Ok(items)
}

fn review_voice_todo(db: &Connection, a: &Access, args: &Value) -> Result<Value> {
    let id = required(args, "id")?;
    // Project aliases accepted by generic handoff tools must never turn a
    // personal confirmation into a share. Only the explicit top-level ID counts.
    if args.get("project_id").map(Value::as_str) != a.project_id().map(Some) {
        return Err(Invalid("请明确选择分享项目"));
    }
    let personal = Access::new(a.principal, None)?;
    let item = voice_suggestions(db, &personal, None)?
        .into_iter()
        .find(|v| v["id"] == id)
        .ok_or(Conflict)?;
    let title = required(&item, "title")?;
    let mid = required(&item, "memory_id")?
        .trim_start_matches("m:")
        .parse::<i64>()
        .map_err(|_| corrupt())?;
    let now = to_iso(Utc::now());
    let todo_id = match required(args, "action")? {
        "confirm" => {
            if let Some(pid) = a.project_id() {
                if !projects::list_projects(db, a.principal, false)?
                    .iter()
                    .any(|project| project.id == pid && project.status == "active")
                {
                    return Err(Forbidden);
                }
            }
            let approved = if args.get("title").is_some() {
                required(args, "title")?.trim()
            } else {
                title
            };
            if approved.chars().count() > 500 {
                return Err(Invalid("待办标题过长"));
            }
            let todo = new_todo(approved, None, None, &now);
            save_todo(db, &todo, 1, &a.scope, &a.source, None)?;
            Some(todo.id)
        }
        "ignore" if a.project_id().is_none() && args.get("title").is_none() => None,
        _ => return Err(Invalid("请选择确认或忽略")),
    };
    // Keep the decision if the preferred device is later removed or corrected.
    let mut proof = db.prepare("SELECT m.id,v.id,
        (SELECT count(*) FROM json_each(m.details,'$.my_todo_evidence') WHERE value=v.id)
        FROM memories m JOIN json_each(m.details,'$.my_todos') j
        JOIN voice_evidence e ON e.memory_id=m.id
        JOIN segments v ON v.id=e.segment_id AND v.id=json_extract(m.details,'$.my_todo_evidence['||j.key||']')
        WHERE m.id=?1
          AND j.value=?2 AND v.text=?3")?;
    let mut rows = proof.query(params![mid, title, item["quote"].as_str()])?;
    while let Some(row) = rows.next()? {
        let memory: i64 = row.get(0)?;
        let sid: i64 = row.get(1)?;
        let anchor = (row.get::<_, i64>(2)? == 1)
            .then(|| hash_token(&json!([sid, item["quote"]]).to_string()));
        for key in std::iter::once(hash_token(title)).chain(anchor) {
            db.execute("INSERT OR IGNORE INTO voice_todo_reviews(memory_id,item_key,todo_id,reviewed_at,reviewed_by) VALUES(?,?,?,?,?)",
                params![memory,key,todo_id,now,a.source])?;
        }
    }
    Ok(json!({"ok":true,"todo_id":todo_id,"project_id":a.project_id()}))
}

fn list_todos(
    db: &Connection,
    a: &Access,
    args: &Value,
    audio_dir: &std::path::Path,
) -> Result<Value> {
    let status = text(args, "status")?.filter(|s| !s.is_empty() && *s != "all");
    let mut out = Vec::new();
    let show_rechecks = a.principal.all_projects()
        && a.sources.is_none()
        && projects::has_table(db, "voice_todo_rechecks")?;
    let mut scopes = vec![a.scope.clone()];
    if a.project_id().is_none() {
        if a.manages_non_project_todos() {
            scopes.push("legacy".into());
            let mut q =
                db.prepare("SELECT DISTINCT scope FROM agent_todos WHERE scope LIKE 'u:%'")?;
            scopes.extend(
                q.query_map([], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }
        if a.principal.all_projects() {
            let mut stmt =
                db.prepare("SELECT DISTINCT scope FROM agent_todos WHERE scope LIKE 'p:%'")?;
            scopes.extend(
                stmt.query_map([], |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        } else {
            scopes.extend(
                a.principal
                    .scopes
                    .iter()
                    .filter_map(|s| s.strip_prefix("project:"))
                    .map(|s| format!("p:{s}")),
            );
        }
    }
    let mut stmt = db.prepare(
        "SELECT item,version,source,material_id,scope,id FROM agent_todos t
       WHERE scope IN (SELECT value FROM json_each(?1))
       AND version=(SELECT max(version) FROM agent_todos WHERE id=t.id) ORDER BY rowid",
    )?;
    let mut rows = stmt.query([json!(scopes).to_string()])?;
    while let Some(row) = rows.next()? {
        if !visible_todo(db, a, &row.get::<_, String>(5)?)? {
            continue;
        }
        let scope: String = row.get(4)?;
        let mut scoped = Access::new(a.principal, scope.strip_prefix("p:"))?;
        scoped.scope = scope;
        let mut todo = decode_todo(db, &scoped, row)?;
        if show_rechecks
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM voice_todo_rechecks WHERE todo_id=?)",
                [todo["id"].as_str()],
                |r| r.get::<_, bool>(0),
            )?
        {
            todo["voice_review_required"] = json!(true);
        }
        if status.is_none_or(|s| todo["status"] == s) {
            out.push(todo);
        }
    }
    let suggestions = if status.is_none_or(|s| s == "open") {
        voice_suggestions(db, a, Some(audio_dir))?
    } else {
        Vec::new()
    };
    Ok(json!({"count":out.len(),"items":out,"suggestions":suggestions}))
}

fn delete_or_restore_memory(
    db: &Connection,
    a: &Access,
    tool: &str,
    args: &Value,
) -> Result<Value> {
    let mid = required(args, "memory_id")?
        .strip_prefix("m:")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v > 0)
        .ok_or(Invalid("需要 m:编号"))?;
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM memories WHERE id=?1)",
        [mid],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(Forbidden);
    }
    if tool == "delete_memory" {
        let reason = text(args, "reason")?.unwrap_or("");
        let now = to_iso(Utc::now());
        db.execute(
            "INSERT INTO memory_deletions(memory_id, deleted_at, deleted_by, reason)
             VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(memory_id) DO NOTHING",
            params![mid, now, a.principal.name, reason],
        )?;
        Ok(json!({"deleted": true, "memory_id": args["memory_id"]}))
    } else {
        let changed = db.execute("DELETE FROM memory_deletions WHERE memory_id=?1", [mid])?;
        Ok(json!({"restored": changed == 1, "memory_id": args["memory_id"]}))
    }
}

fn invalidate_project_summary_if_affected(
    db: &Connection,
    scope: &str,
    material_id: &str,
    is_restore: bool,
    now: &str,
) -> Result<()> {
    if !projects::has_table(db, "project_summaries")? {
        return Ok(());
    }
    let row: Option<(i64, String)> = db
        .query_row(
            "SELECT covered_seq, covered_material_ids_json FROM project_summaries WHERE scope=?1",
            [scope],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((covered_seq, covered_ids_json)) = row else {
        return Ok(());
    };
    let affected = if is_restore {
        let mat_rowid: Option<i64> = db
            .query_row(
                "SELECT rowid FROM agent_materials WHERE id=?1 AND scope=?2",
                params![material_id, scope],
                |r| r.get(0),
            )
            .optional()?;
        mat_rowid.is_some_and(|r| r <= covered_seq)
    } else {
        match serde_json::from_str::<Vec<String>>(&covered_ids_json) {
            Ok(ids) => ids.iter().any(|id| id == material_id),
            Err(_) => true, // fail closed on corrupt metadata
        }
    };
    if affected {
        // Never overwrite manual_notes.
        db.execute(
            "UPDATE project_summaries
             SET summary='', overview='', progress_json='[]', decisions_json='[]',
                 handoff_context='', covered_seq=0, covered_material_ids_json='[]',
                 source_set_json='[]', status='not_organized', last_error=NULL, updated_at=?1
             WHERE scope=?2",
            params![now, scope],
        )?;
    }
    Ok(())
}

fn delete_or_restore_material(
    db: &Connection,
    a: &Access,
    tool: &str,
    args: &Value,
) -> Result<Value> {
    let id = required(args, "material_id")?;
    let actual_scope: Option<String> = if a.can_read_all_non_project() {
        db.query_row(
            "SELECT scope FROM agent_materials WHERE id=?1 AND substr(scope,1,2)='u:'",
            [id],
            |r| r.get(0),
        )
        .optional()?
    } else {
        db.query_row(
            "SELECT scope FROM agent_materials WHERE id=?1 AND scope=?2",
            params![id, a.scope],
            |r| r.get(0),
        )
        .optional()?
    };
    let Some(actual_scope) = actual_scope else {
        return Err(Forbidden);
    };
    if tool == "delete_material" {
        let reason = text(args, "reason")?.unwrap_or("");
        let now = to_iso(Utc::now());
        let changed = db.execute(
            "INSERT INTO material_deletions(material_id, deleted_at, deleted_by, reason)
             VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(material_id) DO NOTHING",
            params![id, now, a.source, reason],
        )?;
        if changed == 1 {
            db.execute(
                "INSERT INTO agent_changes(cursor,scope,source,operation,record_id,version,session_id,digest,at)
                 VALUES(?,?,?,'delete_material',?,1,'',?,?)",
                params![generate_uuid_v4(), actual_scope, a.source, id, hash_token(&args.to_string()), now],
            )?;
            invalidate_project_summary_if_affected(db, &actual_scope, id, false, &now)?;
        }
        Ok(json!({"deleted": true, "material_id": id}))
    } else {
        let now = to_iso(Utc::now());
        let changed = db.execute("DELETE FROM material_deletions WHERE material_id=?1", [id])?;
        if changed == 1 {
            db.execute(
                "INSERT INTO agent_changes(cursor,scope,source,operation,record_id,version,session_id,digest,at)
                 VALUES(?,?,?,'restore_material',?,1,'',?,?)",
                params![
                    generate_uuid_v4(),
                    actual_scope,
                    a.source,
                    id,
                    hash_token(&args.to_string()),
                    now
                ],
            )?;
            invalidate_project_summary_if_affected(db, &actual_scope, id, true, &now)?;
        }
        Ok(json!({"restored": changed == 1, "material_id": id}))
    }
}

fn delete_fact(db: &Connection, a: &Access, args: &Value) -> Result<Value> {
    let id = required(args, "fact_id")?;
    let row = db
        .query_row(
            "SELECT f.id, f.material_id, m.source, f.statement, f.state, f.version
             FROM agent_current_facts f JOIN agent_materials m ON m.id=f.material_id
             WHERE f.id=?1 AND m.scope=?2",
            params![id, a.scope],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(Forbidden)?;
    let (fid, mid, source, statement, state, version) = row;
    if is_material_deleted(db, &mid)? || !a.can_see(&source) {
        return Err(Forbidden);
    }
    if !a.principal.is_owner() && source != a.source {
        return Err(Forbidden);
    }
    if let Some(expected) = args.get("version").and_then(Value::as_i64) {
        if expected != version {
            return Err(Conflict);
        }
    }
    if state == "retracted" {
        return Ok(json!({"deleted": true, "changed": false, "fact_id": fid, "version": version}));
    }
    let reason = text(args, "reason")?.unwrap_or("deleted");
    let now = to_iso(Utc::now());
    db.execute(
        "INSERT INTO agent_fact_edits(fact_id,version,actor,at,reason,statement,state)
         VALUES(?1,?2,?3,?4,?5,?6,'retracted')",
        params![fid, version + 1, a.source, now, reason, statement],
    )?;
    db.execute(
        "INSERT INTO agent_changes(cursor,scope,source,operation,record_id,version,session_id,digest,at)
         VALUES(?,?,?,'delete_fact',?,?,'',?,?)",
        params![
            generate_uuid_v4(),
            a.scope,
            source,
            fid,
            version + 1,
            hash_token(&args.to_string()),
            now
        ],
    )?;
    Ok(json!({"deleted": true, "changed": true, "fact_id": fid, "version": version + 1}))
}

#[derive(Debug, Clone, Default)]
pub struct RecentTurnsQuery {
    pub limit: usize,
    pub order: String,
    pub query: String,
    pub include_reply: bool,
    pub since: Option<String>,
    pub until: Option<String>,
    pub agent: Option<String>,
    pub source: Option<String>,
    pub session_id: Option<String>,
    pub cursor: Option<String>,
}

/// Resolve a caller-supplied agent/source filter strictly against server-bound
/// identities: local `agent:<id>`, namespaced synced `remote:<inst>:<src>`, or
/// local `tokens.name` mapped to `agent:<id>`. Never matches client `description`.
pub(super) fn resolve_source_identifier(db: &Connection, raw: &str) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if let Some(rest) = trimmed.strip_prefix("agent:") {
        return Ok(rest.parse::<i64>().ok().map(|_| trimmed.to_owned()));
    }
    if let Some(rest) = trimmed.strip_prefix("remote:") {
        let valid_part = |s: &str| {
            !s.is_empty()
                && s.len() <= 256
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        };
        if let Some((inst, inner)) = rest.split_once(':') {
            if valid_part(inst) && valid_part(inner) && trimmed.len() <= 256 {
                return Ok(Some(trimmed.to_owned()));
            }
        }
        return Ok(None);
    }
    let tid: Option<i64> = db
        .query_row("SELECT id FROM tokens WHERE name=?1", [trimmed], |r| r.get(0))
        .optional()?;
    Ok(tid.map(|id| format!("agent:{id}")))
}

/// Strictly resolve server-bound agent/source filter against `tokens` table and caller grants.
/// Never matches client-reported `description`. Unauthorized or unknown filters yield `"[]"`.
fn resolve_source_filter(
    db: &Connection,
    a: &Access,
    agent_arg: Option<&str>,
    source_arg: Option<&str>,
) -> Result<Option<String>> {
    let mut resolved: Option<String> = None;
    for raw in [agent_arg, source_arg].into_iter().flatten() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(candidate) = resolve_source_identifier(db, trimmed)? else {
            return Ok(Some("[]".to_owned()));
        };
        if !a.can_see(&candidate) {
            return Ok(Some("[]".to_owned()));
        }
        if let Some(ref prev) = resolved {
            if *prev != candidate {
                return Ok(Some("[]".to_owned()));
            }
        } else {
            resolved = Some(candidate);
        }
    }
    Ok(resolved
        .map(|s| json!([s]).to_string())
        .or_else(|| a.sources.clone()))
}

pub(super) fn time_source_label(occurred_at: &Option<String>) -> &'static str {
    if occurred_at.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        "occurred_at"
    } else {
        "received_at_fallback"
    }
}

impl Store {
    fn turn_vector_matches(
        &self, a: &Access, engine: Option<&crate::semantic::SemanticEngine>,
        query: &str, include_reply: bool, agent: Option<&str>, source: Option<&str>,
    ) -> Result<Option<String>> {
        let Some(engine) = engine else { return Ok(None) };
        if query.trim().is_empty() || a.non_project_memory_denied() || !engine.is_enabled() || engine.is_low_power() {
            return Ok(None);
        }
        let sources: Option<Vec<String>> = {
            let db = self.conn.lock().unwrap();
            if a.principal.id != 0 && principal_snapshot(&db, a.principal.id)?.as_ref() != Some(a.principal) {
                return Err(Forbidden);
            }
            resolve_source_filter(&db, a, agent, source)?
                .map(|raw| serde_json::from_str(&raw).map_err(|_| corrupt())).transpose()?
        };
        let all_np = a.can_read_all_non_project();
        let scope = (!all_np).then_some(a.scope.as_str());
        let kind = if include_reply { "material" } else { "user_input" };
        // Do not truncate before session/time filtering and chronological pagination.
        let Ok(Some(hits)) = engine.search_vectors(self, query, scope, sources.as_deref(), Some(kind), usize::MAX) else {
            return Ok(None);
        };
        let ids: Vec<_> = hits.into_iter().filter(|h| !all_np || h.scope.starts_with("u:"))
            .map(|h| h.ref_id).collect();
        Ok(Some(json!(ids).to_string()))
    }

    pub fn search_project_turns(
        &self, principal: &Principal, project_id: &str, q: &RecentTurnsQuery,
        semantic: Option<&crate::semantic::SemanticEngine>,
    ) -> Result<Value> {
        let a = Access::new(principal, Some(project_id))?;
        a.authorize("recall")?;
        let matches = self.turn_vector_matches(&a, semantic, &q.query, q.include_reply,
            q.agent.as_deref(), q.source.as_deref())?;
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if principal.id != 0 && principal_snapshot(&tx, principal.id)?.as_ref() != Some(principal) {
            return Err(Forbidden);
        }
        query_recent_turns_inner(&tx, &a, q, matches.as_deref())
    }
}

/// Query recent turns ordered by `effective_ts_us` descending (tie-broken by
/// `rowid` descending) using SQLite composite indexes and keyset pagination
/// (`O(limit)` memory). Optionally reverses the returned page for chronological
/// reading order (`order = "asc"`).
pub fn query_recent_turns(
    conn: &Connection,
    principal: &Principal,
    project_id: Option<&str>,
    q: &RecentTurnsQuery,
) -> Result<Value> {
    let a = Access::new(principal, project_id)?;
    a.authorize("recall")?;
    query_recent_turns_inner(conn, &a, q, None)
}

fn query_recent_turns_inner(
    db: &Connection,
    a: &Access,
    q: &RecentTurnsQuery,
    vector_ids: Option<&str>,
) -> Result<Value> {
    let n = if q.limit == 0 {
        20
    } else {
        q.limit.clamp(1, 200)
    };
    let asc_output = q.order.eq_ignore_ascii_case("asc");
    let sources = if a.non_project_memory_denied() {
        Some("[]".to_owned())
    } else {
        resolve_source_filter(db, a, q.agent.as_deref(), q.source.as_deref())?
    };
    let session_filter = q.session_id.as_deref().filter(|s| !s.is_empty());
    let has_del = projects::has_table(db, "material_deletions")?;
    let del_sql = if has_del {
        "AND NOT EXISTS (SELECT 1 FROM material_deletions d WHERE d.material_id=agent_materials.id)"
    } else {
        ""
    };
    let since_us = q.since.as_deref().map(parse_rfc3339_us);
    let until_us = q.until.as_deref().map(parse_rfc3339_us);
    let query_lc = q.query.to_lowercase();
    let has_query = !query_lc.is_empty();
    let use_index = has_column(db, "agent_materials", "effective_ts_us")?;
    let all_np = a.can_read_all_non_project();

    let mut items = Vec::new();
    let mut size = 0usize;
    let mut has_more = false;

    if use_index {
        let cur_scope_sql = if all_np {
            "(?2 IS NOT NULL AND substr(scope,1,2)='u:')"
        } else {
            "scope=?2"
        };
        let main_scope_sql = if all_np {
            "(?1 IS NOT NULL AND substr(scope,1,2)='u:')"
        } else {
            "scope=?1"
        };
        let cursor_pair: Option<(i64, i64)> =
            if let Some(cur) = q.cursor.as_deref().filter(|s| !s.is_empty()) {
                let csql = format!(
                    "SELECT effective_ts_us, rowid FROM agent_materials
                     WHERE id=?1 AND {cur_scope_sql} AND turn IS NOT NULL
                       AND (?3 IS NULL OR source IN (SELECT value FROM json_each(?3)))
                       AND (?4 IS NULL OR session_id=?4)
                       {del_sql}"
                );
                let found: Option<(i64, i64)> = db
                    .query_row(&csql, params![cur, a.scope, sources, session_filter], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .optional()?;
                Some(found.ok_or(Invalid("游标无效，请从头查询"))?)
            } else {
                None
            };
        let (cur_ts, cur_seq) = cursor_pair.map_or((None, None), |(t, seq)| (Some(t), Some(seq)));
        let has_title = has_column(db, "agent_materials", "session_title")?;
        let title_sel = if has_title {
            ", NULLIF(trim(session_title), '')"
        } else {
            ", NULL"
        };
        let sql = format!(
            "SELECT id, turn, source, session_id, occurred_at, received_at{title_sel}
             FROM agent_materials
             WHERE {main_scope_sql}
               AND (?2 IS NULL OR source IN (SELECT value FROM json_each(?2)))
               AND (?3 IS NULL OR session_id=?3)
               AND turn IS NOT NULL
               AND (?4 IS NULL OR effective_ts_us>=?4)
               AND (?5 IS NULL OR effective_ts_us<=?5)
               AND (?6='' OR instr(lower(json_extract(turn,'$.user')),?6)>0
                    OR (?7 AND instr(lower(json_extract(turn,'$.reply')),?6)>0)
                    OR id IN (SELECT value FROM json_each(?11)))
               AND (?8 IS NULL OR effective_ts_us<?8 OR (effective_ts_us=?8 AND rowid<?9))
               {del_sql}
             ORDER BY effective_ts_us DESC, rowid DESC
             LIMIT ?10"
        );
        let mut stmt = db.prepare(&sql)?;
        let mut rows = stmt.query(params![
            a.scope,
            sources,
            session_filter,
            since_us,
            until_us,
            query_lc,
            q.include_reply,
            cur_ts,
            cur_seq,
            (n + 1) as i64,
            vector_ids,
        ])?;
        while let Some(r) = rows.next()? {
            if items.len() == n {
                has_more = true;
                break;
            }
            let id: String = r.get(0)?;
            let turn_raw: String = r.get(1)?;
            let source: String = r.get(2)?;
            let session_id: String = r.get(3)?;
            let occurred_at: Option<String> = r.get(4)?;
            let received_at: String = r.get(5)?;
            let session_title: Option<String> = r.get(6)?;
            size += turn_raw.len();
            if size > 1_500_000 && !items.is_empty() {
                has_more = true;
                break;
            }
            let turn: Value = serde_json::from_str(&turn_raw).map_err(|_| corrupt())?;
            let time_source = time_source_label(&occurred_at);
            let mut obj = json!({
                "material_id": id,
                "text": turn["user"],
                "turn": turn,
                "source": source,
                "session_id": session_id,
                "occurred_at": occurred_at,
                "received_at": received_at,
                "time_source": time_source,
            });
            if let Some(t) = session_title {
                obj["session_title"] = json!(t);
            }
            items.push(obj);
        }
    } else {
        // Fallback for legacy read-only databases opened before `effective_ts_us` migration.
        let main_scope_sql = if all_np {
            "(?1 IS NOT NULL AND substr(scope,1,2)='u:')"
        } else {
            "scope=?1"
        };
        let sql = format!(
            "SELECT rowid, id, turn, source, session_id, occurred_at, received_at
             FROM agent_materials
             WHERE {main_scope_sql}
               AND (?2 IS NULL OR source IN (SELECT value FROM json_each(?2)))
               AND (?3 IS NULL OR session_id=?3)
               AND turn IS NOT NULL
               {del_sql}"
        );
        let mut stmt = db.prepare(&sql)?;
        let mut rows_vec: Vec<(i64, i64, String, String, String, String, Option<String>, String)> =
            Vec::new();
        let mut rows = stmt.query(params![a.scope, sources, session_filter])?;
        while let Some(r) = rows.next()? {
            let rowid: i64 = r.get(0)?;
            let id: String = r.get(1)?;
            let turn_raw: String = r.get(2)?;
            let source: String = r.get(3)?;
            let session_id: String = r.get(4)?;
            let occurred_at: Option<String> = r.get(5)?;
            let received_at: String = r.get(6)?;
            let eff_str = occurred_at
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(received_at.as_str());
            let ts = parse_rfc3339_us(eff_str);
            if since_us.is_some_and(|s| ts < s) || until_us.is_some_and(|u| ts > u) {
                continue;
            }
            if has_query {
                let turn_val: Value = serde_json::from_str(&turn_raw).map_err(|_| corrupt())?;
                let user_hit = turn_val["user"]
                    .as_str()
                    .is_some_and(|u| u.to_lowercase().contains(&query_lc));
                let reply_hit = q.include_reply
                    && turn_val["reply"]
                        .as_str()
                        .is_some_and(|rp| rp.to_lowercase().contains(&query_lc));
                if !user_hit && !reply_hit {
                    continue;
                }
            }
            rows_vec.push((ts, rowid, id, turn_raw, source, session_id, occurred_at, received_at));
        }
        rows_vec.sort_by(|x, y| y.0.cmp(&x.0).then_with(|| y.1.cmp(&x.1)));
        let start_idx = if let Some(cur) = q.cursor.as_deref().filter(|s| !s.is_empty()) {
            rows_vec
                .iter()
                .position(|row| row.2 == cur)
                .map(|idx| idx + 1)
                .ok_or(Invalid("游标无效，请从头查询"))?
        } else {
            0
        };
        for row in &rows_vec[start_idx..] {
            if items.len() == n {
                has_more = true;
                break;
            }
            size += row.3.len();
            if size > 1_500_000 && !items.is_empty() {
                has_more = true;
                break;
            }
            let turn: Value = serde_json::from_str(&row.3).map_err(|_| corrupt())?;
            items.push(json!({
                "material_id": row.2,
                "text": turn["user"],
                "turn": turn,
                "source": row.4,
                "session_id": row.5,
                "occurred_at": row.6,
                "received_at": row.7,
                "time_source": time_source_label(&row.6),
            }));
        }
    }

    // Cursor always points to the oldest turn in this page (last item before optional reversal).
    let next_cursor = if has_more {
        items
            .last()
            .map(|i| i["material_id"].clone())
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    if asc_output {
        items.reverse();
    }
    Ok(json!({
        "items": items,
        "turns": items,
        "user_inputs": items,
        "has_more": has_more,
        "next_cursor": next_cursor,
        "search_mode": if use_index && vector_ids.is_some() { "hybrid" } else { "exact" },
        "order": if asc_output { "asc" } else { "desc" },
        "project_id": a.project_id(),
    }))
}

fn count_unorganized_turns(db: &Connection, a: &Access, covered_seq: i64) -> Result<i64> {
    if a.non_project_memory_denied() {
        return Ok(0);
    }
    let has_del = projects::has_table(db, "material_deletions")?;
    let del_sql = if has_del {
        "AND NOT EXISTS (SELECT 1 FROM material_deletions d WHERE d.material_id=agent_materials.id)"
    } else {
        ""
    };
    let scope_sql = if a.can_read_all_non_project() {
        "(?1 IS NOT NULL AND substr(scope,1,2)='u:')"
    } else {
        "scope=?1"
    };
    let count_sql = format!(
        "SELECT count(*) FROM agent_materials
         WHERE {scope_sql} AND rowid>?2
           AND (?3 IS NULL OR source IN (SELECT value FROM json_each(?3)))
           {del_sql}"
    );
    Ok(db.query_row(
        &count_sql,
        params![a.scope, covered_seq, a.sources],
        |r| r.get(0),
    )?)
}

pub(super) fn preview_text(raw: &str, max_chars: usize) -> Option<String> {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let count = collapsed.chars().count();
    if count <= max_chars {
        Some(collapsed)
    } else {
        let mut s: String = collapsed.chars().take(max_chars).collect();
        s.push('…');
        Some(s)
    }
}

pub(super) fn user_preview_for_rowid(db: &Connection, rowid: i64, max_chars: usize) -> Result<Option<String>> {
    let turn_raw: Option<String> = db
        .query_row(
            "SELECT turn FROM agent_materials WHERE rowid=?1",
            [rowid],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(raw) = turn_raw else {
        return Ok(None);
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Ok(None);
    };
    Ok(val["user"].as_str().and_then(|u| preview_text(u, max_chars)))
}

pub(super) fn session_title_for_row_or_group(
    db: &Connection,
    scope: &str,
    source: &str,
    session_id: &str,
    rowid: i64,
    del_sql: &str,
    eff_expr: &str,
) -> Result<Option<String>> {
    if !has_column(db, "agent_materials", "session_title")? {
        return Ok(None);
    }
    let found: Option<Option<String>> = if session_id.is_empty() {
        db.query_row(
            "SELECT NULLIF(trim(session_title), '') FROM agent_materials WHERE rowid=?1",
            [rowid],
            |r| r.get(0),
        )
        .optional()?
    } else {
        let sql = format!(
            "SELECT NULLIF(trim(session_title), '') FROM agent_materials
             WHERE scope=?1 AND source=?2 AND session_id=?3
               AND session_title IS NOT NULL AND trim(session_title)<>''
               {del_sql}
             ORDER BY {eff_expr} DESC, rowid DESC LIMIT 1"
        );
        db.query_row(&sql, params![scope, source, session_id], |r| r.get(0))
            .optional()?
    };
    Ok(found.flatten())
}

pub(super) fn material_preview_for_rowid(
    db: &Connection,
    mat_id: &str,
    rowid: i64,
    max_chars: usize,
) -> Result<Option<String>> {
    if let Some(p) = user_preview_for_rowid(db, rowid, max_chars)? {
        return Ok(Some(p));
    }
    let stmt_text: Option<String> = db
        .query_row(
            "SELECT statement FROM agent_current_facts WHERE material_id=?1 AND state!='retracted' ORDER BY ordinal ASC LIMIT 1",
            [mat_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(stmt_text.and_then(|s| preview_text(&s, max_chars)))
}

fn list_project_sessions(db: &Connection, a: &Access, limit: usize) -> Result<Vec<Value>> {
    if a.non_project_memory_denied() {
        return Ok(Vec::new());
    }
    let has_del = projects::has_table(db, "material_deletions")?;
    let del_sql = if has_del {
        "AND NOT EXISTS (SELECT 1 FROM material_deletions d WHERE d.material_id=m.id)"
    } else {
        ""
    };
    let use_eff_ts = has_column(db, "agent_materials", "effective_ts_us")?;
    let eff_expr = if use_eff_ts {
        "m.effective_ts_us"
    } else {
        "CAST((julianday(coalesce(nullif(trim(m.occurred_at),''), m.received_at)) - 2440587.5) * 86400000000.0 AS INTEGER)"
    };
    let scope_sql = if a.can_read_all_non_project() {
        "(?1 IS NOT NULL AND substr(m.scope,1,2)='u:')"
    } else {
        "m.scope=?1"
    };
    let sql = format!(
        "WITH ranked AS (
             SELECT m.rowid AS seq, m.id, m.source, m.session_id, m.occurred_at, m.received_at,
                    {eff_expr} AS eff_ts,
                    CASE WHEN m.session_id <> '' THEN m.session_id ELSE m.id END AS group_key,
                    row_number() OVER (
                        PARTITION BY m.source, CASE WHEN m.session_id <> '' THEN m.session_id ELSE m.id END
                        ORDER BY {eff_expr} DESC, m.rowid DESC
                    ) AS rn_desc,
                    row_number() OVER (
                        PARTITION BY m.source, CASE WHEN m.session_id <> '' THEN m.session_id ELSE m.id END
                        ORDER BY {eff_expr} ASC, m.rowid ASC
                    ) AS rn_asc,
                    count(*) OVER (
                        PARTITION BY m.source, CASE WHEN m.session_id <> '' THEN m.session_id ELSE m.id END
                    ) AS turn_count
             FROM agent_materials m
             WHERE {scope_sql}
               AND (?2 IS NULL OR m.source IN (SELECT value FROM json_each(?2)))
               {del_sql}
         )
         SELECT l.session_id, l.source, l.turn_count, f.seq, l.seq, l.id, l.occurred_at, l.received_at, f.id
         FROM ranked l
         JOIN ranked f ON f.source = l.source AND f.group_key = l.group_key AND f.rn_asc = 1
         WHERE l.rn_desc = 1
         ORDER BY l.eff_ts DESC, l.seq DESC
         LIMIT ?3"
    );
    let mut stmt = db.prepare(&sql)?;
    let groups: Vec<(String, String, i64, i64, i64, String, Option<String>, String, String)> = stmt
        .query_map(params![a.scope, a.sources, limit as i64], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::with_capacity(groups.len());
    for (sid, src, count, first_rowid, latest_rowid, mid, occ, rec, first_id) in groups {
        let first_preview = material_preview_for_rowid(db, &first_id, first_rowid, 80)?;
        let latest_preview = material_preview_for_rowid(db, &mid, latest_rowid, 120)?;
        let explicit_title = session_title_for_row_or_group(
            db,
            &a.scope,
            &src,
            &sid,
            latest_rowid,
            &del_sql.replace("m.id", "agent_materials.id"),
            &eff_expr.replace("m.effective_ts_us", "effective_ts_us").replace("m.occurred_at", "occurred_at").replace("m.received_at", "received_at"),
        )?;
        let title = explicit_title
            .or_else(|| first_preview.clone())
            .unwrap_or_else(|| {
                if sid.is_empty() {
                    String::new()
                } else {
                    sid.clone()
                }
            });
        let time_source = time_source_label(&occ);
        out.push(json!({
            "session_id": sid,
            "agent": src,
            "title": title,
            "first_user_preview": first_preview,
            "latest_user_preview": latest_preview,
            "turn_count": count,
            "material_id": mid,
            "latest_material_id": mid,
            "latest_occurred_at": occ,
            "latest_received_at": rec,
            "time_source": time_source,
        }));
    }
    Ok(out)
}

fn read_organized_summary(db: &Connection, a: &Access) -> Result<(Value, &'static str, i64)> {
    if a.non_project_memory_denied() {
        return Ok((Value::Null, "restricted_fallback", 0));
    }
    if !projects::has_table(db, "project_summaries")? {
        return Ok((Value::Null, "not_organized", count_unorganized_turns(db, a, 0)?));
    }
    let row = db
        .query_row(
            "SELECT summary, overview, progress_json, decisions_json, handoff_context,
                    covered_seq, covered_material_ids_json, source_set_json,
                    model_id, status, last_error, manual_notes, updated_at
             FROM project_summaries WHERE scope=?1",
            [&a.scope],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, String>(12)?,
                ))
            },
        )
        .optional()?;
    let Some((
        summary_text,
        overview,
        progress_json,
        decisions_json,
        handoff_context,
        covered_seq,
        covered_ids_json,
        source_set_json,
        model_id,
        status,
        last_error,
        manual_notes,
        updated_at,
    )) = row
    else {
        return Ok((Value::Null, "not_organized", count_unorganized_turns(db, a, 0)?));
    };

    if status == "not_organized" || summary_text.trim().is_empty() {
        return Ok((Value::Null, "not_organized", count_unorganized_turns(db, a, 0)?));
    }

    // Fail closed if metadata JSON is corrupt.
    let Ok(sources) = serde_json::from_str::<Vec<String>>(&source_set_json) else {
        return Ok((Value::Null, "restricted_fallback", count_unorganized_turns(db, a, 0)?));
    };
    let Ok(covered_ids) = serde_json::from_str::<Vec<String>>(&covered_ids_json) else {
        return Ok((Value::Null, "restricted_fallback", count_unorganized_turns(db, a, 0)?));
    };
    // Every contributing source must be allowed for this caller.
    if sources.iter().any(|s| !a.can_see(s)) {
        return Ok((Value::Null, "restricted_fallback", count_unorganized_turns(db, a, 0)?));
    }
    // Any deleted covered material invalidates the organized summary.
    if projects::has_table(db, "material_deletions")? {
        for mid in &covered_ids {
            if is_material_deleted(db, mid)? {
                return Ok((Value::Null, "restricted_fallback", count_unorganized_turns(db, a, 0)?));
            }
        }
    }
    let unorganized_turns = count_unorganized_turns(db, a, covered_seq)?;
    let progress_val: Value = serde_json::from_str(&progress_json).unwrap_or_else(|_| json!([]));
    let decisions_val: Value = serde_json::from_str(&decisions_json).unwrap_or_else(|_| json!([]));
    let summary_obj = json!({
        "summary": summary_text,
        "overview": overview,
        "progress": progress_val,
        "decisions": decisions_val,
        "handoff_context": handoff_context,
        "covered_seq": covered_seq,
        "model_id": model_id,
        "status": status,
        "last_error": last_error,
        "manual_notes": manual_notes,
        "updated_at": updated_at,
        "unorganized_turns": unorganized_turns,
    });
    Ok((summary_obj, "ready", unorganized_turns))
}

#[derive(Default)]
struct HistorySample {
    total: usize,
    excerpts: Vec<Value>,
}

// Navigation only. Count and select IDs under the same grant and snapshot as recent_turns.
// Read only the opening turns, in the reverse of the recent page query order.
fn project_history_sample(
    db: &Connection,
    a: &Access,
    sources: Option<&str>,
    session: Option<&str>,
    recent_count: usize,
    del_sql: &str,
) -> Result<HistorySample> {
    const OPENING: usize = 5;
    let visible = format!(
        "FROM agent_materials m
         WHERE m.scope=?1 AND m.turn IS NOT NULL
         AND (?2 IS NULL OR m.source IN (SELECT value FROM json_each(?2)))
         AND (?3 IS NULL OR m.session_id=?3) {del_sql}"
    );
    let total: usize = db.query_row(
        &format!("SELECT count(*) {visible}"),
        params![a.scope, sources, session],
        |row| row.get(0),
    )?;
    let mut sample = HistorySample {
        total,
        ..Default::default()
    };
    if !has_column(db, "agent_materials", "effective_ts_us")? {
        return Ok(sample);
    }
    // The newest page may overlap the opening. Return only the missing prefix.
    let count = OPENING.min(total.saturating_sub(recent_count));
    let mut stmt = db.prepare(&format!(
        "SELECT m.turn,m.source,m.session_id,m.occurred_at,m.received_at,m.id {visible}
         ORDER BY m.effective_ts_us, m.rowid LIMIT ?4"
    ))?;
    let mut rows = stmt.query(params![a.scope, sources, session, count])?;
    while let Some(row) = rows.next()? {
        let raw: String = row.get(0)?;
        let original: Value = serde_json::from_str(&raw).map_err(|_| corrupt())?;
        let Some(user) = original["user"].as_str().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let session_id: String = row.get(2)?;
        let id: String = row.get(5)?;
        let mut turn = json!({
            "user": user.chars().take(512).collect::<String>(),
            "source": original["source"],
        });
        let mut truncated = user.chars().nth(512).is_some();
        if let Some(reply) = original["reply"].as_str() {
            truncated |= reply.chars().nth(256).is_some();
            turn["reply"] = json!(reply.chars().take(256).collect::<String>());
        }
        let occurred: Option<String> = row.get(3)?;
        sample.excerpts.push(json!({
            "material_id": id, "turn": turn, "user_offset": 0, "truncated": truncated,
            "source": row.get::<_, String>(1)?, "session_id": session_id,
            "occurred_at": occurred, "received_at": row.get::<_, String>(4)?,
            "time_source": time_source_label(&occurred),
        }));
    }
    Ok(sample)
}

fn summary(db: &Connection, a: &Access, args: &Value) -> Result<Value> {
    let offset = args
        .get("requirement_offset")
        .map(|x| {
            x.as_u64()
                .filter(|v| *v <= i32::MAX as u64)
                .ok_or(Invalid("要求分页偏移无效"))
        })
        .transpose()?
        .unwrap_or(0);
    let recent_limit = args
        .get("recent_limit")
        .map(|x| {
            x.as_u64()
                .map(|v| v.clamp(1, 200) as usize)
                .ok_or(Invalid("最近对话数量无效"))
        })
        .transpose()?
        .unwrap_or(20);
    let session_filter = text(args, "session_id")?.filter(|s| !s.trim().is_empty());
    let agent_arg = text(args, "agent")?.filter(|s| !s.trim().is_empty());
    let source_arg = text(args, "source")?.filter(|s| !s.trim().is_empty());
    let has_agent_filter = agent_arg.is_some() || source_arg.is_some();
    let is_scoped = session_filter.is_some() || has_agent_filter;
    let fact_sources = if a.non_project_memory_denied() {
        Some("[]".to_owned())
    } else {
        resolve_source_filter(db, a, agent_arg, source_arg)?
    };
    let resolved_agent_label = if has_agent_filter {
        let mut out_agent = None;
        for raw in [agent_arg, source_arg].into_iter().flatten() {
            if let Some(id) = resolve_source_identifier(db, raw)? {
                if a.can_see(&id) {
                    out_agent = Some(id);
                }
                break;
            }
        }
        out_agent
    } else {
        None
    };

    let has_del = projects::has_table(db, "material_deletions")?;
    let del_sql = if has_del {
        "AND NOT EXISTS (SELECT 1 FROM material_deletions d WHERE d.material_id=m.id)"
    } else {
        ""
    };
    let facts_scope_sql = if a.can_read_all_non_project() {
        "(?1 IS NOT NULL AND substr(m.scope,1,2)='u:')"
    } else {
        "m.scope=?1"
    };
    // Only the reported type defines a section. Keep the legacy offset for
    // decisions, including conflicting statements with identical topic keys.
    let sql = format!(
        "WITH ranked AS (
        SELECT f.*,m.source,
        row_number() OVER (PARTITION BY f.type ORDER BY f.event_at DESC,f.ordinal DESC) AS position
        FROM agent_current_facts f JOIN agent_materials m ON m.id=f.material_id
        WHERE {facts_scope_sql}
        AND (?2 IS NULL OR m.source IN (SELECT value FROM json_each(?2)))
        AND (?4 IS NULL OR m.session_id=?4)
        AND f.type!='observation' AND f.state!='retracted'
        {del_sql}
    ) SELECT id,material_id,type,topic_key,condition_key,statement,event_at,source,state,version,reported_statement
        FROM ranked WHERE (type='decision' AND position BETWEEN ?3+1 AND ?3+11)
        OR (type!='decision' AND position<=15) ORDER BY type,position"
    );
    let mut stmt = db.prepare(&sql)?;
    let mut out = json!({"project_id":a.project_id(),"requirements":[],"decisions":[],"next":[],"blockers":[],
        "recent_progress":[],"verification":[],"failed_attempts":[],"completed":[],"suggestions":[],
        "goal":[],"next_requirement_offset":null});
    let mut rows = stmt.query(params![a.scope, fact_sources, offset, session_filter])?;
    while let Some(row) = rows.next()? {
        let kind: String = row.get(2)?;
        let bucket = match kind.as_str() {
            "decision" => "decisions",
            "progress" => "recent_progress",
            "suggestion" => "suggestions",
            "blocker" => "blockers",
            "goal" | "next" => &kind,
            _ => return Err(corrupt()),
        };
        let entries = out[bucket].as_array_mut().ok_or_else(corrupt)?;
        if bucket == "decisions" && entries.len() == 10 {
            out["next_requirement_offset"] = json!(offset + 10);
        } else {
            entries.push(fact(row)?);
        }
    }

    // Project metadata & bindings
    out["project"] = match a.project_id() {
        Some(pid) => match projects::get_project(db, a.principal, pid)? {
            Some(rec) => json!(rec),
            None => json!({"id": pid, "display_name": pid, "status": "active", "bindings": []}),
        },
        None => Value::Null,
    };

    // Visible project sessions list (always returned for cross-agent session discovery).
    let sessions = list_project_sessions(db, a, 20)?;

    // Recent raw turns (chronological reading order, scoped to session/agent when requested).
    let recent_q = RecentTurnsQuery {
        limit: recent_limit,
        order: "asc".into(),
        include_reply: true,
        agent: agent_arg.map(str::to_owned),
        source: source_arg.map(str::to_owned),
        session_id: session_filter.map(str::to_owned),
        ..Default::default()
    };
    let turns_res = query_recent_turns_inner(db, a, &recent_q, None)?;
    out["recent_turns"] = turns_res["turns"].clone();
    out["has_more_turns"] = turns_res["has_more"].clone();
    out["turns_cursor"] = turns_res["next_cursor"].clone();

    // Project-level todos (gated by commitments:read, single source of truth with list_todos).
    let (mut proj_open_todos, mut proj_done_todos) = (Vec::new(), Vec::new());
    let (mut scoped_open_todos, mut scoped_done_todos) = (Vec::new(), Vec::new());
    if a.principal.can_read_commitments() {
        let mut tstmt = db.prepare(
            "SELECT item,version,source,material_id,id FROM agent_todos t
             WHERE scope=?1 AND version=(SELECT max(version) FROM agent_todos WHERE id=t.id)
             ORDER BY rowid",
        )?;
        let mut trows = tstmt.query([&a.scope])?;
        while let Some(r) = trows.next()? {
            let tid: String = r.get(4)?;
            if !visible_todo(db, a, &tid)? {
                continue;
            }
            let todo = decode_todo(db, a, r)?;
            let is_done = todo["status"] == "done";
            if is_scoped {
                let via_material: bool = db.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM agent_todos td
                        JOIN agent_materials m ON m.id=td.material_id AND m.scope=td.scope
                        WHERE td.id=?1 AND td.scope=?2
                          AND (?3 IS NULL OR m.session_id=?3)
                          AND (?4 IS NULL OR m.source IN (SELECT value FROM json_each(?4)))
                    )",
                    params![tid, a.scope, session_filter, fact_sources],
                    |rr| rr.get(0),
                )?;
                let via_change: bool = if via_material {
                    false
                } else {
                    db.query_row(
                        "SELECT EXISTS(
                            SELECT 1 FROM agent_changes c
                            WHERE c.record_id=?1 AND c.scope=?2
                              AND c.operation IN ('create_todo', 'update_todo')
                              AND c.session_id<>''
                              AND (?3 IS NULL OR c.session_id=?3)
                              AND (?4 IS NULL OR c.source IN (SELECT value FROM json_each(?4)))
                        )",
                        params![tid, a.scope, session_filter, fact_sources],
                        |rr| rr.get(0),
                    )?
                };
                if via_material || via_change {
                    if is_done {
                        scoped_done_todos.push(todo.clone());
                    } else {
                        scoped_open_todos.push(todo.clone());
                    }
                }
            }
            if is_done {
                proj_done_todos.push(todo);
            } else {
                proj_open_todos.push(todo);
            }
        }
    }

    let (organized, proj_summary_status, unorganized_turns) = read_organized_summary(db, a)?;
    let has_organized = !organized.is_null();

    let project_progress = json!({
        "scope": "project",
        "open_todos": proj_open_todos,
        "done_todos": proj_done_todos,
        "total_todos": proj_open_todos.len() + proj_done_todos.len(),
        "recent_progress": if is_scoped { json!([]) } else { out["recent_progress"].clone() },
        "completed": if is_scoped { json!([]) } else { out["completed"].clone() },
        "next": if is_scoped { json!([]) } else { out["next"].clone() },
        "blockers": if is_scoped { json!([]) } else { out["blockers"].clone() },
    });

    out["sessions"] = json!(sessions);
    out["unorganized_turns"] = json!(unorganized_turns);
    out["project_shared"] = json!({
        "scope": "project",
        "organized_summary": organized,
        "summary_status": proj_summary_status,
        "unorganized_turns": unorganized_turns,
        "progress": project_progress,
        "sessions": out["sessions"].clone(),
    });

    if is_scoped {
        let mode = if session_filter.is_some() {
            "session"
        } else {
            "agent"
        };
        out["scope_context"] = json!({
            "mode": mode,
            "session_id": session_filter,
            "agent": resolved_agent_label,
        });
        out["progress"] = json!({
            "scope": mode,
            "open_todos": scoped_open_todos,
            "done_todos": scoped_done_todos,
            "total_todos": scoped_open_todos.len() + scoped_done_todos.len(),
            "recent_progress": out["recent_progress"].clone(),
            "completed": out["completed"].clone(),
            "next": out["next"].clone(),
            "blockers": out["blockers"].clone(),
        });
        out["organized_summary"] = Value::Null;
        out["summary_status"] = json!("project_summary_only");
        out["handoff_mode"] = json!("raw_only");
        out["session_context"] = json!({
            "scope": mode,
            "session_id": session_filter,
            "agent": resolved_agent_label,
            "turns": out["recent_turns"].clone(),
            "has_more_turns": out["has_more_turns"].clone(),
            "turns_cursor": out["turns_cursor"].clone(),
            "facts": {
                "requirements": out["requirements"].clone(),
                "decisions": out["decisions"].clone(),
                "next": out["next"].clone(),
                "blockers": out["blockers"].clone(),
                "recent_progress": out["recent_progress"].clone(),
                "verification": out["verification"].clone(),
                "failed_attempts": out["failed_attempts"].clone(),
                "completed": out["completed"].clone(),
                "suggestions": out["suggestions"].clone(),
                "goal": out["goal"].clone(),
            },
            "todos": out["progress"].clone(),
        });
    } else {
        out["scope_context"] = json!({
            "mode": "project",
            "session_id": Value::Null,
            "agent": Value::Null,
        });
        out["progress"] = out["project_shared"]["progress"].clone();
        out["organized_summary"] = out["project_shared"]["organized_summary"].clone();
        out["summary_status"] = json!(proj_summary_status);
        out["handoff_mode"] = json!(if has_organized {
            "organized_and_raw"
        } else {
            "raw_only"
        });
        out["session_context"] = Value::Null;
    }
    if a.project_id().is_some() {
        let recent_count = turns_res["turns"].as_array().ok_or_else(corrupt)?.len();
        let sample = if turns_res["has_more"] == true {
            project_history_sample(
                db,
                a,
                fact_sources.as_deref(),
                session_filter,
                recent_count,
                del_sql,
            )?
        } else {
            HistorySample { total: recent_count, ..Default::default() }
        };
        out["total_turns"] = json!(sample.total);
        out["history_sample"] = json!({
            "incomplete": sample.total > recent_count + sample.excerpts.len()
                || sample.excerpts.iter().any(|v| v["truncated"] == true),
            "backfill": if turns_res["has_more"] == true {
                Some("Chronological sample only. Judge changes from user context across languages, never from wording alone or assistant replies. Stop when the task is supported. For a relevant gap use get_evidence(material_id) or targeted recall. If needed page backward with recall(mode=recent, order=desc, cursor=turns_cursor) in the same scope.")
            } else { None },
        });
        out["older_user_inputs"] = Value::Array(sample.excerpts);
    }

    Ok(out)
}

fn limit(args: &Value) -> Result<usize> {
    args.get("limit")
        .map(|x| {
            x.as_u64()
                .map(|v| v.clamp(1, 200) as usize)
                .ok_or(Invalid("分页大小无效"))
        })
        .unwrap_or(Ok(50))
}
fn recall(db: &Connection, a: &Access, args: &Value, vector_ids: Option<&str>) -> Result<Value> {
    let mode = text(args, "mode")?.unwrap_or("");
    let query = text(args, "query")?.or(text(args, "q")?).unwrap_or("");
    let cursor = text(args, "cursor")?.unwrap_or("");
    let order = text(args, "order")?;
    let recent_turns = args
        .get("recent_turns")
        .map(|v| {
            v.as_u64()
                .map(|x| x.clamp(1, 200) as usize)
                .ok_or(Invalid("recent_turns 无效"))
        })
        .transpose()?;
    let topic = text(args, "topic_key")?;
    let condition = text(args, "condition")?;
    let since = timestamp(args, "since")?;
    let until = timestamp(args, "until")?;
    let agent = text(args, "agent")?;
    let source = text(args, "source")?;
    let session_id = text(args, "session_id")?;
    let include_retracted = args["include_retracted"] == true;
    if let Some(ord) = order {
        if !matches!(ord, "asc" | "desc") {
            return Err(Invalid("order 须为 asc 或 desc"));
        }
    }

    let is_recent_mode = mode == "recent"
        || recent_turns.is_some()
        || (matches!(mode, "dialogue" | "user_inputs") && order == Some("desc"));
    if is_recent_mode {
        if topic.is_some() || condition.is_some() {
            return Err(Invalid("原话查询不接受事实筛选"));
        }
        let n = recent_turns.unwrap_or_else(|| {
            args.get("limit")
                .and_then(Value::as_u64)
                .map(|v| v.clamp(1, 200) as usize)
                .unwrap_or(20)
        });
        let q = RecentTurnsQuery {
            limit: n,
            order: order.unwrap_or("desc").to_owned(),
            query: query.to_owned(),
            include_reply: mode != "user_inputs",
            since,
            until,
            agent: agent.map(str::to_owned),
            source: source.map(str::to_owned),
            session_id: session_id.map(str::to_owned),
            cursor: (!cursor.is_empty()).then(|| cursor.to_owned()),
        };
        return query_recent_turns_inner(db, a, &q, vector_ids);
    }

    let n = limit(args)?;
    let dialogue = mode == "dialogue";
    let inputs = dialogue || mode == "user_inputs";
    // Query filters can only narrow the authenticated source set.
    let sources = if a.non_project_memory_denied() {
        Some("[]".to_owned())
    } else {
        resolve_source_filter(db, a, agent, source)?
    };
    let has_del = projects::has_table(db, "material_deletions")?;
    let del_mat_sql = if has_del {
        "AND NOT EXISTS (SELECT 1 FROM material_deletions d WHERE d.material_id=agent_materials.id)"
    } else {
        ""
    };
    let del_m_sql = if has_del {
        "AND NOT EXISTS (SELECT 1 FROM material_deletions d WHERE d.material_id=m.id)"
    } else {
        ""
    };
    let all_np = a.can_read_all_non_project();
    let (cursor_lookup, sql) = if inputs {
        if topic.is_some() || condition.is_some() {
            return Err(Invalid("原话查询不接受事实筛选"));
        }
        let cur_scope_sql = if all_np {
            "(?2 IS NOT NULL AND substr(scope,1,2)='u:')"
        } else {
            "scope=?2"
        };
        let main_scope_sql = if all_np {
            "(?1 IS NOT NULL AND substr(scope,1,2)='u:')"
        } else {
            "scope=?1"
        };
        let has_title = has_column(db, "agent_materials", "session_title")?;
        let title_sel = if has_title {
            ", NULLIF(trim(session_title), '')"
        } else {
            ", NULL"
        };
        (
            format!(
                "SELECT rowid FROM agent_materials WHERE id=?1 AND {cur_scope_sql} AND turn IS NOT NULL
                 AND (?3 IS NULL OR source IN (SELECT value FROM json_each(?3))) {del_mat_sql}"
            ),
            format!(
                "SELECT id,turn,source,session_id,occurred_at,received_at{title_sel} FROM agent_materials
                 WHERE {main_scope_sql} AND (?2 IS NULL OR source IN (SELECT value FROM json_each(?2))) AND turn IS NOT NULL
                 AND (instr(lower(json_extract(turn,'$.user')),lower(?3))>0 OR (?6 AND instr(lower(json_extract(turn,'$.reply')),lower(?3))>0)
                     OR id IN (SELECT value FROM json_each(?10)))
                 AND (?7 IS NULL OR session_id=?7)
                 AND (?8 IS NULL OR julianday(coalesce(occurred_at,received_at))>=julianday(?8))
                 AND (?9 IS NULL OR julianday(coalesce(occurred_at,received_at))<=julianday(?9))
                 AND rowid>COALESCE(?4,0)
                 {del_mat_sql}
                 ORDER BY rowid LIMIT ?5"
            ),
        )
    } else {
        let retracted_sql = if include_retracted {
            ""
        } else {
            "AND f.state!='retracted'"
        };
        let cur_scope_sql = if all_np {
            "(?2 IS NOT NULL AND substr(m.scope,1,2)='u:')"
        } else {
            "m.scope=?2"
        };
        let main_scope_sql = if all_np {
            "(?1 IS NOT NULL AND substr(m.scope,1,2)='u:')"
        } else {
            "m.scope=?1"
        };
        (
            format!(
                "SELECT f.ordinal FROM agent_current_facts f JOIN agent_materials m ON m.id=f.material_id
                 WHERE f.id=?1 AND {cur_scope_sql} AND (?3 IS NULL OR m.source IN (SELECT value FROM json_each(?3))) {del_m_sql}"
            ),
            format!(
                "SELECT f.id,f.material_id,f.type,f.topic_key,f.condition_key,f.statement,f.event_at,m.source,f.state,f.version,f.reported_statement
                 FROM agent_current_facts f JOIN agent_materials m ON m.id=f.material_id
                 WHERE {main_scope_sql} AND (?2 IS NULL OR m.source IN (SELECT value FROM json_each(?2)))
                 AND instr(lower(f.statement),lower(?3))>0
                 AND (?4 IS NULL OR f.ordinal<?4)
                 AND (?6 IS NULL OR f.topic_key=?6) AND (?7 IS NULL OR f.condition_key=?7)
                 AND (?8 IS NULL OR m.session_id=?8)
                 AND (?9 IS NULL OR julianday(coalesce(f.event_at,m.occurred_at,m.received_at))>=julianday(?9))
                 AND (?10 IS NULL OR julianday(coalesce(f.event_at,m.occurred_at,m.received_at))<=julianday(?10))
                 {retracted_sql}
                 {del_m_sql}
                 ORDER BY f.ordinal DESC LIMIT ?5"
            ),
        )
    };
    let boundary = if cursor.is_empty() {
        None
    } else {
        Some(
            db.query_row(&cursor_lookup, params![cursor, a.scope, sources], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?
            .ok_or(Invalid("游标无效，请从头查询"))?,
        )
    };
    let mut stmt = db.prepare(&sql)?;
    let mut rows = if inputs {
        stmt.query(params![
            a.scope,
            sources,
            query,
            boundary,
            n + 1,
            dialogue,
            session_id.filter(|s| !s.is_empty()),
            since,
            until,
            vector_ids
        ])?
    } else {
        stmt.query(params![
            a.scope,
            sources,
            query,
            boundary,
            n + 1,
            topic,
            condition,
            session_id.filter(|s| !s.is_empty()),
            since,
            until
        ])?
    };
    let mut items = Vec::new();
    let mut size = 0;
    let mut capped = false;
    while let Some(r) = rows.next()? {
        if inputs {
            size += r.get_ref(1)?.as_bytes().map_err(|_| corrupt())?.len();
            if size > 1_500_000 && !items.is_empty() {
                capped = true;
                break;
            }
            let turn: Value =
                serde_json::from_str(&r.get::<_, String>(1)?).map_err(|_| corrupt())?;
            let occurred_at: Option<String> = r.get(4)?;
            let ts_label = time_source_label(&occurred_at);
            let session_title: Option<String> = r.get(6)?;
            let mut obj = json!({"material_id":r.get::<_,String>(0)?,"text":turn["user"],"turn":turn,
                "source":r.get::<_,String>(2)?,"session_id":r.get::<_,String>(3)?,
                "occurred_at":occurred_at,"received_at":r.get::<_,String>(5)?,
                "time_source":ts_label});
            if let Some(t) = session_title {
                obj["session_title"] = json!(t);
            }
            items.push(obj);
        } else {
            items.push(fact(r)?);
        }
    }
    let more = capped || items.len() > n;
    items.truncate(n);
    let next = if more {
        items[items.len() - 1][if inputs { "material_id" } else { "id" }].clone()
    } else {
        Value::Null
    };
    let mut out = json!({"has_more":more,"next_cursor":next,"project_id":a.project_id()});
    if inputs {
        out["search_mode"] = json!(if vector_ids.is_some() { "hybrid" } else { "exact" });
        out["user_inputs"] = json!(items);
    } else {
        out["hits"] = json!(items);
    }
    Ok(out)
}

fn changes(db: &Connection, a: &Access, args: &Value) -> Result<Value> {
    let n = limit(args)?;
    let cursor = text(args, "cursor")?.unwrap_or("");
    let mem_scope_sql = if a.can_read_all_non_project() {
        "(?1 IS NOT NULL AND substr(scope,1,2)='u:')"
    } else {
        "scope=?1"
    };
    let can_read_mem_changes = a.principal.can_read_memories() && !a.non_project_memory_denied();
    // Expose random cursors, never global sequence numbers or hidden counts.
    // Invalidated cursors are explicit errors, never an empty completed page.
    let boundary = if cursor.is_empty() {
        0
    } else {
        let cur_sql = format!(
            "SELECT seq,operation,record_id FROM agent_changes
             WHERE (?2 IS NULL OR source IN (SELECT value FROM json_each(?2)))
             AND ((operation IN ('report','link_evidence','confirm_fact','update_fact','delete_fact','delete_material','restore_material') AND ?3 AND {mem_scope_sql})
                  OR (operation IN ('create_todo','update_todo') AND ?4 AND scope=?1))
             AND cursor=?5"
        );
        let (seq, op, id) = db
            .query_row(
                &cur_sql,
                params![
                    a.scope,
                    a.sources,
                    can_read_mem_changes,
                    a.principal.can_read_commitments(),
                    cursor
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
            .ok_or(Invalid("游标无效，请从头查询"))?;
        if !visible_change(db, a, &op, &id)? {
            return Err(Invalid("游标无效，请从头查询"));
        }
        seq
    };
    let list_sql = format!(
        "SELECT cursor,operation,record_id,version,source,at FROM agent_changes
      WHERE (?2 IS NULL OR source IN (SELECT value FROM json_each(?2)))
      AND ((operation IN ('report','link_evidence','confirm_fact','update_fact','delete_fact','delete_material','restore_material') AND ?3 AND {mem_scope_sql})
           OR (operation IN ('create_todo','update_todo') AND ?4 AND scope=?1))
      AND seq>?5 ORDER BY seq"
    );
    let mut stmt = db.prepare(&list_sql)?;
    let mut rows = stmt.query(params![
        a.scope,
        a.sources,
        can_read_mem_changes,
        a.principal.can_read_commitments(),
        boundary
    ])?;
    let mut items = Vec::new();
    let mut last = cursor.to_string();
    let mut more = false;
    while let Some(r) = rows.next()? {
        let id: String = r.get(2)?;
        let operation: String = r.get(1)?;
        if !visible_change(db, a, &operation, &id)? {
            continue;
        }
        if items.len() == n {
            more = true;
            break;
        }
        last = r.get(0)?;
        let mut change = json!({"operation":operation,"id":id,"version":r.get::<_,i64>(3)?,
            "source":r.get::<_,String>(4)?,"at":r.get::<_,String>(5)?});
        change[if operation.ends_with("_fact") {
            "fact_id"
        } else if operation == "link_evidence" {
            "link_id"
        } else if operation == "report" || operation.ends_with("_material") {
            "material_id"
        } else {
            "todo_id"
        }] = json!(id);
        items.push(change);
    }
    Ok(json!({"changes":items,"cursor":last,"next_cursor":last,"has_more":more}))
}

#[path = "projects.rs"]
pub mod projects;

#[path = "journal.rs"]
mod journal;
use journal::{browse, link, linked, visible_change};

#[path = "edits.rs"]
mod edits;
