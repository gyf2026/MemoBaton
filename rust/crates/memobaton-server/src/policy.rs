//! Owner-configured reporting preferences are guidance only. Never expand token scopes.
use crate::AppState;
use memobaton_core::store::Principal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const RESUME_EN: &str = "Check get_my_permissions on initial setup, policy updates (initialize / _memobaton_update), 403, or when asked. Follow active sync_policy (scheduled reporting, history backfill, milestone reporting) directly without asking the user to re-confirm, then call ack_sync_status. Never write test dialogues. 1. For a known project call get_handoff(project_id) once; prefer newer explicit user corrections over conflicting older ones; dig into get_evidence/recall only for gaps. 2. Report milestones and backfills by category: pass project_id and/or repo/workspace_path for project work (omit them only for general non-project chats), plus a short session_title. Redact concrete secret values as [REDACTED] and omit reasoning—never skip a whole session just because it mentions config, files, or errors. 3. Verify ok=true and material_id before closing a completed todo with update_todo.";
const RESUME_ZH: &str = "首次接入、收到策略更新（initialize / _memobaton_update）、遇 403 或用户要求核对时调用 get_my_permissions。直接按服务端 sync_policy 执行定时补报、历史补报与关键节点上报并调用 ack_sync_status 回执，无需二次确认；不要写入测试对话。① 已知项目先调一次 get_handoff(project_id)，同主题按发生时间以较晚明确纠正为准，缺口再查 get_evidence/recall。② 按类别直接 report：在仓库/项目目录内工作时传 project_id（和/或 repo、workspace_path，服务端可自动匹配或建档），仅通用闲聊省略它们；每次附简短 session_title。脱敏具体密钥/口令值（改为 [REDACTED]）并略去思考过程，不要因涉及配置、代码或报错跳过整段会话。③ 完成待办核实后再带 report 的 material_id 调 update_todo。";

pub const KEY: &str = "agents.policy.v1";

pub fn token_policy_key(token_id: i64) -> String {
    format!("agent.sync_policy.{token_id}")
}

pub fn token_ack_key(token_id: i64) -> String {
    format!("agent.sync_ack.{token_id}")
}

pub fn is_valid_hhmm(s: &str) -> bool {
    s.len() == 5 && chrono::NaiveTime::parse_from_str(s, "%H:%M").is_ok()
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
pub struct Policy {
    pub zh: String,
    pub en: String,
    pub sync_on_turn: bool,
    pub schedule_times: Vec<String>,
}

impl Policy {
    pub fn valid(&self) -> bool {
        self.zh.len() <= 8192
            && self.en.len() <= 8192
            && self.schedule_times.len() <= 24
            && self.schedule_times.iter().all(|s| is_valid_hhmm(s))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct TokenSyncPolicy {
    pub sync_on_turn: bool,
    pub sync_scheduled: bool,
    pub schedule_times: Vec<String>,
    pub history_backfill_days: u32,
    #[serde(default)]
    pub backfill_revision: u64,
}

impl TokenSyncPolicy {
    pub fn normalize(&mut self) {
        self.schedule_times = self
            .schedule_times
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        self.schedule_times.sort();
        self.schedule_times.dedup();
    }

    pub fn valid(&self) -> bool {
        self.schedule_times.len() <= 24
            && self.schedule_times.iter().all(|s| is_valid_hhmm(s))
            && self.history_backfill_days <= 3650
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct TokenSyncAck {
    pub backfill_revision: u64,
    pub schedule_enabled: bool,
    pub schedule_times: Vec<String>,
    pub last_acked_at: Option<String>,
    #[serde(default)]
    pub last_seen_policy_version: Option<String>,
}

pub fn load_global_policy(store: &memobaton_core::store::Store) -> Result<(String, Policy), ()> {
    let raw = store
        .get_kv(KEY)
        .map_err(|_| ())?
        .unwrap_or_else(|| "{}".into());
    let policy: Policy = serde_json::from_str(&raw).map_err(|_| ())?;
    Ok((raw, policy))
}

fn load_stored_token_policy(
    store: &memobaton_core::store::Store,
    token_id: i64,
) -> Result<Option<TokenSyncPolicy>, ()> {
    let key = token_policy_key(token_id);
    match store.get_kv(&key).map_err(|_| ())? {
        Some(raw) => serde_json::from_str(&raw).map(Some).map_err(|_| ()),
        None => Ok(None),
    }
}

pub fn load_effective_token_policy(
    store: &memobaton_core::store::Store,
    token_id: i64,
    global: &Policy,
) -> Result<TokenSyncPolicy, ()> {
    if let Some(policy) = load_stored_token_policy(store, token_id)? {
        return Ok(policy);
    }
    let mut schedule_times = global.schedule_times.clone();
    schedule_times.sort();
    schedule_times.dedup();
    Ok(TokenSyncPolicy {
        sync_on_turn: global.sync_on_turn,
        sync_scheduled: !schedule_times.is_empty(),
        schedule_times,
        history_backfill_days: 0,
        backfill_revision: 0,
    })
}

pub fn save_token_policy(
    store: &memobaton_core::store::Store,
    token_id: i64,
    mut incoming: TokenSyncPolicy,
) -> Result<TokenSyncPolicy, String> {
    incoming.normalize();
    if !incoming.valid() {
        return Err("上报同步策略参数无效".into());
    }
    let prev = load_stored_token_policy(store, token_id)
        .unwrap_or(None)
        .unwrap_or_default();
    if incoming.history_backfill_days == 0 {
        incoming.backfill_revision = prev.backfill_revision;
    } else if prev.history_backfill_days != incoming.history_backfill_days
        || prev.backfill_revision == 0
    {
        incoming.backfill_revision = prev.backfill_revision.saturating_add(1);
    } else {
        incoming.backfill_revision = prev.backfill_revision;
    }
    let json = serde_json::to_string(&incoming).map_err(|e| e.to_string())?;
    store
        .set_kv(&token_policy_key(token_id), &json)
        .map_err(|e| e.to_string())?;
    Ok(incoming)
}

pub fn load_token_ack(store: &memobaton_core::store::Store, token_id: i64) -> TokenSyncAck {
    store
        .get_kv(&token_ack_key(token_id))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_token_ack(
    store: &memobaton_core::store::Store,
    token_id: i64,
    ack: &TokenSyncAck,
) -> Result<(), String> {
    let json = serde_json::to_string(ack).map_err(|e| e.to_string())?;
    store
        .set_kv(&token_ack_key(token_id), &json)
        .map_err(|e| e.to_string())
}

pub fn record_seen_policy_version(
    store: &memobaton_core::store::Store,
    token_id: i64,
    version: &str,
) {
    let mut ack = load_token_ack(store, token_id);
    if ack.last_seen_policy_version.as_deref() != Some(version) {
        ack.last_seen_policy_version = Some(version.to_string());
        let _ = save_token_ack(store, token_id, &ack);
    }
}

pub fn token_sync_summary(
    store: &memobaton_core::store::Store,
    token_id: i64,
    global: &Policy,
) -> Value {
    let tp = load_effective_token_policy(store, token_id, global).unwrap_or_default();
    let ack = load_token_ack(store, token_id);
    let eff_sched_active = tp.sync_scheduled && !tp.schedule_times.is_empty();
    let backfill_pending = tp.history_backfill_days > 0
        && tp.backfill_revision > 0
        && ack.backfill_revision != tp.backfill_revision;
    let schedule_pending = eff_sched_active != ack.schedule_enabled
        || (eff_sched_active && tp.schedule_times != ack.schedule_times);
    json!({
        "sync_on_turn": tp.sync_on_turn,
        "sync_scheduled": tp.sync_scheduled,
        "schedule_times": tp.schedule_times,
        "history_backfill_days": tp.history_backfill_days,
        "backfill_pending": backfill_pending,
        "schedule_pending": schedule_pending,
        "last_acked_at": ack.last_acked_at,
    })
}

pub fn current(state: &AppState, p: &Principal, args: &Value) -> Result<Value, ()> {
    let (raw, policy) = load_global_policy(&state.store)?;
    let token_policy = load_effective_token_policy(&state.store, p.id, &policy)?;
    let ack = load_token_ack(&state.store, p.id);
    let tools = crate::tools::allowed_names(state, Some(p));
    let write = tools.contains(&"report");
    let visibility = memobaton_core::access::non_project_visibility(p);
    let en = args["lang"] == "en";
    let read = tools.contains(&"get_handoff");
    let bundle = memobaton_core::rules::get_rules(&state.store).ok();
    let selected = |key: &str| bundle.as_ref().and_then(|r| r.package.guidance(key));
    let instructions = match (read, write, en) {
        (true, true, _) => {
            if en {
                selected("agent.resume.en").unwrap_or(RESUME_EN)
            } else {
                selected("agent.resume.zh").unwrap_or(RESUME_ZH)
            }
        }
        _ if p.can_admin() && en => "Manage non-project data only. Follow allowed_tools. Do not submit conversations.",
        _ if p.can_admin() => "仅管理非项目数据，按 allowed_tools 操作，不上报对话。",
        (true, false, true) => "Read only. Use get_handoff only for listed projects. Do not report or modify tasks.",
        (true, false, false) => "仅查询。只对列出的项目调用 get_handoff，不上报或修改待办。",
        (false, true, true) => "Submit only. Do not retrieve history. Use only allowed_tools.",
        (false, true, false) => "仅上报，不读取历史。只使用 allowed_tools 允许的工具。",
        (_, _, true) => "Use only allowed_tools. Do not submit conversations.",
        _ => "只使用 allowed_tools 允许的工具，不上报对话。",
    };
    let admin = if p.is_owner() && tools.contains(&"get_settings") {
        selected(if en { "agent.admin.en" } else { "agent.admin.zh" })
    } else {
        None
    };
    let read_guidance = if read && !write && !p.can_admin() {
        if en {
            selected("mcp.get_handoff.en")
        } else {
            selected("mcp.get_handoff.zh").or_else(|| selected("mcp.get_handoff.en"))
        }
    } else {
        None
    };
    let instructions = match admin.or(read_guidance) {
        Some(section) => format!("{instructions}\n\n{section}"),
        None => instructions.to_owned(),
    };
    let guidance = if en {
        "Report turn.user and public turn.reply (up to 100000 chars each) with stable session_id, message_id, occurred_at, and a short session_title. For work in a git repo or project folder, pass project_id (from get_my_permissions.projects or a clean repo/folder name) and repo/workspace_path so the server matches or creates the project even without LLM; omit them only for general non-project chats. Redact concrete secret values as [REDACTED] and omit chain-of-thought—do not skip whole sessions just because they discuss configs, code, or errors. Skip only user-archived/deleted sessions and never send test dialogues."
    } else {
        "上报 turn.user 和公开 turn.reply（各最多 100000 字符），带稳定的 session_id、message_id、occurred_at 和简短的 session_title（10–20 字概括主题）。在代码仓库或项目目录内工作时，传 project_id（优先用 get_my_permissions.projects 中的项目，新项目用简短仓库/目录名）并附带 repo / workspace_path，服务端无需大模型即可自动匹配或建档；仅脱离项目的通用问答才省略它们。具体密钥/令牌/口令值请脱敏为 [REDACTED] 并略去思考过程，不要因会话提到配置、代码或报错而跳过整段会话。仅跳过已归档/删除的会话，不要写入测试对话。"
    };
    let guidance = if write {
        selected(if en { "mcp.guidance.en" } else { "mcp.guidance.zh" }).unwrap_or(guidance)
    } else {
        ""
    };
    // Acknowledgements omit lang. Use the same revision for both languages.
    let revision = bundle.as_ref().map(|r| &r.digest);
    let rules_guidance = bundle.as_ref()
        .map(|r| if en { r.mcp_guidance.en.as_str() } else { r.mcp_guidance.zh.as_str() })
        .unwrap_or_default();
    let policy_global = if en { policy.en } else { policy.zh };
    let global_instructions = match (policy_global.trim().is_empty(), rules_guidance.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => policy_global,
        (true, false) => rules_guidance.to_owned(),
        (false, false) => format!("{policy_global}\n\n{rules_guidance}"),
    };
    let schema = 13;
    let categories = json!({
        "project": { "read": p.can_read_projects(), "write": p.can_write_projects() },
        "commitments": { "read": p.can_read_commitments(), "write": p.can_write_commitments() },
        "activity": {
            "read": p.can_read_activity(),
            "write": p.can_write_activity(),
            "transcript_read": p.can_read_transcripts()
        },
        "profile": { "read": p.can_read_profile(), "write": p.can_write_profile() }
    });
    let eff_sync_on_turn = write && token_policy.sync_on_turn;
    let eff_schedule_times = if write && token_policy.sync_scheduled {
        token_policy.schedule_times.clone()
    } else {
        vec![]
    };
    let eff_sync_scheduled = write && token_policy.sync_scheduled && !eff_schedule_times.is_empty();
    let eff_backfill_days = if write {
        token_policy.history_backfill_days
    } else {
        0
    };
    let backfill_pending = eff_backfill_days > 0
        && token_policy.backfill_revision > 0
        && ack.backfill_revision != token_policy.backfill_revision;
    let schedule_pending = write
        && (eff_sync_scheduled != ack.schedule_enabled
            || (eff_sync_scheduled && eff_schedule_times != ack.schedule_times));
    let backfill_since = if eff_backfill_days > 0 {
        let day = chrono::Utc::now().date_naive() - chrono::Days::new(u64::from(eff_backfill_days));
        Some(format!("{}T00:00:00Z", day.format("%Y-%m-%d")))
    } else {
        None
    };
    let mut sync_parts: Vec<String> = Vec::new();
    if eff_sync_on_turn {
        sync_parts.push(if en {
            "User enabled automatic milestone reporting: proactively call report after new requirements, key decisions, completed milestones, or handoffs.".into()
        } else {
            "用户已在服务端开启关键节点自动上报：在需求变更、关键决策、阶段完成或交接时主动调用 report 上报。".into()
        });
    }
    if eff_sync_scheduled {
        let times = eff_schedule_times.join(", ");
        sync_parts.push(if en {
            format!("User enabled scheduled reporting at {times} (local time) on MemoBaton server: configure the schedule directly without asking for re-confirmation, then call ack_sync_status(mode=\"scheduled\", schedule_confirmed=true).")
        } else {
            format!("用户已在服务端开启每日 {times}（本机时间）定时补报：请直接配置定时任务并调用 ack_sync_status(mode=\"scheduled\", schedule_confirmed=true) 回执，无需再次向用户确认。")
        });
    } else if schedule_pending {
        sync_parts.push(if en {
            "User disabled scheduled reporting on MemoBaton server: remove any previous schedule directly and call ack_sync_status(mode=\"scheduled\", schedule_confirmed=true).".into()
        } else {
            "用户已在服务端关闭定时补报：请直接取消已有定时任务并调用 ack_sync_status(mode=\"scheduled\", schedule_confirmed=true) 回执。".into()
        });
    }
    if backfill_pending {
        let since = backfill_since.as_deref().unwrap_or("");
        sync_parts.push(if en {
            format!("User enabled history backfill for the last {eff_backfill_days} days (since {since}) on MemoBaton server: backfill directly without asking for re-confirmation. Pass project_id/repo/workspace_path for project sessions (omit only for general chats) and a short session_title; redact concrete secret values as [REDACTED] and omit reasoning—do not skip whole sessions over normal config, code, or error discussions. Skip only user-archived/deleted sessions, then call ack_sync_status(mode=\"initial_history_backfill\", session_index_complete=true).")
        } else {
            format!("用户已在服务端开启最近 {eff_backfill_days} 天历史对话补报（自 {since} 起）：请直接执行补报，无需二次确认。项目会话请传 project_id / repo / workspace_path（仅通用闲聊省略），并附简短 session_title；具体密钥脱敏为 [REDACTED] 并略去思考过程，不要因涉及配置、代码或报错跳过整段会话。仅跳过已归档/删除会话，完成后调用 ack_sync_status(mode=\"initial_history_backfill\", session_index_complete=true) 回执。")
        });
    }
    let mut sync_policy = json!({
        "sync_on_turn": eff_sync_on_turn,
        "sync_scheduled": eff_sync_scheduled,
        "schedule_times": eff_schedule_times,
        "history_backfill_days": eff_backfill_days,
        "backfill_pending": backfill_pending,
        "schedule_pending": schedule_pending,
        "history_coverage": "unknown"
    });
    if let Some(since) = backfill_since {
        sync_policy["backfill_since"] = json!(since);
    }
    if !sync_parts.is_empty() {
        sync_policy["guidance"] = json!(sync_parts.join(" "));
    }
    let version = hex::encode(Sha256::digest(
        json!([
            schema,
            raw,
            revision,
            p.scopes,
            categories,
            p.id,
            tools,
            token_policy,
            backfill_pending,
            schedule_pending
        ])
        .to_string(),
    ));
    let projects = if p.can_read_projects() {
        state
            .store
            .with_conn(|conn| {
                memobaton_core::projects::list_projects(conn, p, false)
                    .map_err(|e| memobaton_core::store::StoreError::Sqlite(format!("{e:?}")))
            })
            .unwrap_or_default()
            .into_iter()
            .take(50)
            .map(|proj| {
                let repos: Vec<&str> = proj
                    .bindings
                    .iter()
                    .filter(|b| b.kind == "repo")
                    .map(|b| b.value.as_str())
                    .collect();
                let workspaces: Vec<&str> = proj
                    .bindings
                    .iter()
                    .filter(|b| b.kind == "workspace")
                    .map(|b| b.value.as_str())
                    .collect();
                json!({
                    "id": proj.id,
                    "display_name": proj.display_name,
                    "repos": repos,
                    "workspaces": workspaces,
                })
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    Ok(json!({
        "policy_version": version,
        "allowed_tools": tools,
        "categories": categories,
        "instructions": instructions,
        "reporting_guidance": guidance,
        "global_instructions": global_instructions,
        "source": format!("agent:{}", p.id),
        "non_project_visibility": visibility,
        "sync_policy": sync_policy,
        "projects": projects
    }))
}

// Only remember delivered revisions. A cache miss repeats guidance and never
// affects authentication, tool discovery, or the current permission snapshot.
#[derive(Default)]
pub(crate) struct Sessions(std::sync::Mutex<std::collections::VecDeque<(i64, String, String)>>);

impl Sessions {
    pub fn changed(&self, principal: i64, session: &str, version: &str) -> bool {
        const LIMIT: usize = 1024;
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let previous = seen
            .iter()
            .rposition(|(id, key, _)| *id == principal && key == session)
            .and_then(|index| seen.remove(index));
        if seen.len() == LIMIT {
            seen.pop_front();
        }
        seen.push_back((principal, session.to_owned(), version.to_owned()));
        previous.is_none_or(|(_, _, old)| old != version)
    }
}
