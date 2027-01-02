//! Project identity, repository/workspace normalization, bindings, and
//! transactional merge/undo with strict principal authorization.

use super::{corrupt, HandoffError, Result};
use crate::store::{to_iso, Principal};
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_GIT_PORTS: &[u16] = &[22, 80, 443];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectBinding {
    pub id: i64,
    pub project_id: String,
    pub kind: String,
    pub value: String,
    pub normalized: String,
    pub device_id: String,
    pub confirmed: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectRecord {
    pub id: String,
    pub display_name: String,
    pub status: String,
    pub manual_notes: String,
    pub manual_override: bool,
    pub bindings: Vec<ProjectBinding>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectQuery {
    pub project_id: Option<String>,
    pub name: Option<String>,
    pub repo: Option<String>,
    pub workspace_path: Option<String>,
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectResolution {
    pub status: String, // "matched" | "ambiguous" | "unmatched"
    pub match_reason: String,
    pub project: Option<ProjectRecord>,
    pub candidates: Vec<ProjectRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectMergeReceipt {
    pub merge_id: i64,
    pub source_project_id: String,
    pub target_project_id: String,
    pub source_display_name: String,
    pub target_display_name: String,
    pub merged_at: String,
    pub undone_at: Option<String>,
    pub moved_materials: usize,
    pub moved_todos: usize,
    pub moved_changes: usize,
    pub moved_bindings: usize,
    pub moved_links: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct MovedRecords {
    material_ids: Vec<String>,
    todo_keys: Vec<(String, i64)>,
    change_seqs: Vec<i64>,
    renamed_changes: Vec<(i64, Option<String>)>,
    binding_ids: Vec<i64>,
    link_ids: Vec<String>,
    #[serde(default)]
    vector_keys: Vec<(String, String)>,
    source_prev_status: String,
}

pub fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        if r.get::<_, String>(1)? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn ensure_project_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS projects (
            id TEXT PRIMARY KEY,
            display_name TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'active',
            manual_notes TEXT NOT NULL DEFAULT '',
            manual_override INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS project_bindings (
            id INTEGER PRIMARY KEY,
            project_id TEXT NOT NULL,
            kind TEXT NOT NULL CHECK(kind IN ('repo','workspace','alias')),
            value TEXT NOT NULL,
            normalized TEXT NOT NULL,
            device_id TEXT NOT NULL DEFAULT '',
            confirmed INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL,
            UNIQUE(project_id, kind, normalized, device_id)
        );
        CREATE INDEX IF NOT EXISTS project_bindings_lookup
            ON project_bindings(kind, normalized, device_id);
        CREATE INDEX IF NOT EXISTS project_bindings_project
            ON project_bindings(project_id);
        CREATE TABLE IF NOT EXISTS project_merges (
            id INTEGER PRIMARY KEY,
            source_project_id TEXT NOT NULL,
            target_project_id TEXT NOT NULL,
            source_display_name TEXT NOT NULL,
            target_display_name TEXT NOT NULL,
            merged_at TEXT NOT NULL,
            undone_at TEXT,
            moved_json TEXT NOT NULL DEFAULT '{}'
        );",
    )?;
    if !has_column(conn, "project_merges", "moved_json")? {
        conn.execute(
            "ALTER TABLE project_merges ADD COLUMN moved_json TEXT NOT NULL DEFAULT '{}'",
            [],
        )?;
    }
    Ok(())
}

fn can_read_project(principal: &Principal, project_id: &str) -> bool {
    principal.can_read_projects() && principal.allows_project(project_id)
}

fn can_write_project(principal: &Principal, project_id: &str) -> bool {
    principal.can_write_projects() && principal.allows_project(project_id)
}

fn can_merge_projects(principal: &Principal, src_id: &str, dst_id: &str) -> bool {
    principal.can_write_projects()
        && principal.allows_project(src_id)
        && principal.allows_project(dst_id)
}

fn invalidate_project_summary(conn: &Connection, scope: &str, now: &str) -> rusqlite::Result<()> {
    if !has_table(conn, "project_summaries")? {
        return Ok(());
    }
    conn.execute(
        "UPDATE project_summaries SET
            summary = '',
            overview = '',
            progress_json = '[]',
            decisions_json = '[]',
            handoff_context = '',
            covered_seq = 0,
            covered_material_ids_json = '[]',
            source_set_json = '[]',
            status = 'stale',
            last_error = NULL,
            updated_at = ?1
         WHERE scope = ?2",
        params![now, scope],
    )?;
    Ok(())
}

fn validate_project_id(id: &str) -> Result<&str> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed != id
        || trimmed.len() > 256
        || trimmed.chars().any(char::is_control)
    {
        return Err(HandoffError::Invalid("无效项目标识"));
    }
    Ok(trimmed)
}

fn validate_status(status: &str) -> Result<&str> {
    match status {
        "active" | "paused" | "done" | "archived" => Ok(status),
        _ => Err(HandoffError::Invalid("无效项目状态")),
    }
}

fn is_prose_or_control(s: &str) -> bool {
    s.chars()
        .any(|c| c.is_control() || matches!(c, '。' | '，' | '；' | '！' | '？' | '\n' | '\r'))
}

fn is_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\'))
        || path.starts_with("\\\\")
}

/// Normalize git remote URLs into lowercase `host/owner/repo` (keeping non-default ports).
/// Rejects prose, invalid schemes, whitespace, credentials-only hosts, and shallow paths.
pub fn normalize_repo_fingerprint(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.len() > 512
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
        || is_prose_or_control(raw)
    {
        return String::new();
    }

    let explicit_remote = raw.contains("://") || raw.contains('@');
    let (host_raw, port_opt, path_raw) = if let Some(scheme_pos) = raw.find("://") {
        let scheme = raw[..scheme_pos].to_ascii_lowercase();
        if !matches!(
            scheme.as_str(),
            "http" | "https" | "ssh" | "git" | "git+ssh"
        ) {
            return String::new();
        }
        let rest = &raw[scheme_pos + 3..];
        let (authority, path_part) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i + 1..]),
            None => return String::new(),
        };
        let host_port = authority.rsplit('@').next().unwrap_or("");
        if host_port.is_empty() {
            return String::new();
        }
        let (h, p) = split_host_port(host_port);
        (h, p, path_part)
    } else if let Some(colon_pos) = raw.find(':') {
        let before = &raw[..colon_pos];
        let after = &raw[colon_pos + 1..];
        // Bare URL with port: host:2222/owner/repo.git
        if !before.contains('/') && !before.contains('@') {
            if let Some(slash_pos) = after.find('/') {
                let maybe_port = &after[..slash_pos];
                if !maybe_port.is_empty() && maybe_port.bytes().all(|b| b.is_ascii_digit()) {
                    let port = maybe_port.parse::<u16>().ok();
                    if port.is_none() {
                        return String::new();
                    }
                    (before, port, &after[slash_pos + 1..])
                } else {
                    // SCP-like without user: host:owner/repo.git
                    (before, None, after)
                }
            } else {
                // SCP-like without slash: invalid repo path
                return String::new();
            }
        } else if !before.contains('/') {
            // SCP-like with user: git@github.com:User/Repo.git
            let h = before.rsplit('@').next().unwrap_or("");
            (h, None, after)
        } else {
            return String::new();
        }
    } else {
        // Bare host/owner/repo.git
        let Some(slash_pos) = raw.find('/') else {
            return String::new();
        };
        (&raw[..slash_pos], None, &raw[slash_pos + 1..])
    };

    let host = host_raw.trim().to_ascii_lowercase();
    if host.is_empty()
        || (!explicit_remote
            && !host.contains('.')
            && host != "localhost"
            && !host.starts_with('['))
    {
        return String::new();
    }
    let valid_host = if host.starts_with('[') && host.ends_with(']') {
        host[1..host.len() - 1]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b':')
    } else {
        host.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
            && !host.starts_with('.')
            && !host.ends_with('.')
            && !host.contains("..")
    };
    if !valid_host {
        return String::new();
    }

    let host_with_port = match port_opt {
        Some(p) if !DEFAULT_GIT_PORTS.contains(&p) => format!("{host}:{p}"),
        _ => host,
    };

    // Strip query / fragment
    let path_clean = path_raw
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('/')
        .to_ascii_lowercase();
    let path_no_git = path_clean
        .strip_suffix(".git")
        .unwrap_or(&path_clean)
        .trim_matches('/');

    let segments: Vec<&str> = path_no_git.split('/').collect();
    if segments.len() < 2 {
        return String::new();
    }
    for seg in &segments {
        if seg.is_empty()
            || *seg == "."
            || *seg == ".."
            || !seg.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
            })
        {
            return String::new();
        }
    }

    format!("{host_with_port}/{}", segments.join("/"))
}

fn split_host_port(host_port: &str) -> (&str, Option<u16>) {
    if let Some(end_bracket) = host_port.find(']') {
        let host = &host_port[..=end_bracket];
        let rest = &host_port[end_bracket + 1..];
        if let Some(port_str) = rest.strip_prefix(':') {
            return (host, port_str.parse::<u16>().ok());
        }
        return (host, None);
    }
    if let Some(colon) = host_port.rfind(':') {
        let host = &host_port[..colon];
        let port_str = &host_port[colon + 1..];
        if !port_str.is_empty() && port_str.bytes().all(|b| b.is_ascii_digit()) {
            return (host, port_str.parse::<u16>().ok());
        }
    }
    (host_port, None)
}

/// Normalize a workspace path (Unix absolute, `~`, Windows drive, or UNC).
/// Returns empty string for prose, URLs, relative paths, or invalid input.
pub fn normalize_workspace_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 500
        || trimmed.contains("://")
        || is_prose_or_control(trimmed)
    {
        return String::new();
    }
    let valid = trimmed.starts_with('/')
        || trimmed.starts_with("~/")
        || trimmed.starts_with("~\\")
        || is_windows_path(trimmed);
    if !valid {
        return String::new();
    }
    let mut normalized = trimmed.replace('\\', "/");
    // Collapse redundant trailing slashes while preserving "/" and "C:/"
    let min_len = if normalized.len() >= 3
        && normalized.as_bytes()[0].is_ascii_alphabetic()
        && normalized.as_bytes()[1] == b':'
        && normalized.as_bytes()[2] == b'/'
    {
        3
    } else if normalized.starts_with("//") {
        2
    } else {
        1
    };
    while normalized.len() > min_len && normalized.ends_with('/') {
        normalized.pop();
    }
    normalized
}

fn workspace_match_key(normalized: &str) -> String {
    if is_windows_path(normalized) || normalized.starts_with("//") {
        normalized.to_ascii_lowercase()
    } else {
        normalized.to_owned()
    }
}

/// Infer OS family from a workspace path.
pub fn infer_device_family(path: &str) -> &'static str {
    let trimmed = path.trim();
    if is_windows_path(trimmed) {
        "Windows"
    } else if trimmed.starts_with("/Users/") || trimmed.starts_with("/Applications/") {
        "macOS"
    } else if trimmed.starts_with("/home/") {
        "Linux"
    } else {
        ""
    }
}

fn norm_alias(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn load_bindings(conn: &Connection, project_id: &str) -> rusqlite::Result<Vec<ProjectBinding>> {
    let mut stmt = conn.prepare(
        "SELECT id, project_id, kind, value, normalized, device_id, confirmed, created_at
         FROM project_bindings WHERE project_id=?1 ORDER BY kind, normalized, device_id, id",
    )?;
    let rows = stmt
        .query_map([project_id], |r| {
            Ok(ProjectBinding {
                id: r.get(0)?,
                project_id: r.get(1)?,
                kind: r.get(2)?,
                value: r.get(3)?,
                normalized: r.get(4)?,
                device_id: r.get(5)?,
                confirmed: r.get::<_, i64>(6)? != 0,
                created_at: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn load_project_row(
    conn: &Connection,
    project_id: &str,
) -> rusqlite::Result<Option<ProjectRecord>> {
    let row = conn
        .query_row(
            "SELECT id, display_name, status, manual_notes, manual_override, created_at, updated_at
             FROM projects WHERE id=?1",
            [project_id],
            |r| {
                Ok(ProjectRecord {
                    id: r.get(0)?,
                    display_name: r.get(1)?,
                    status: r.get(2)?,
                    manual_notes: r.get(3)?,
                    manual_override: r.get::<_, i64>(4)? != 0,
                    bindings: Vec::new(),
                    created_at: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            },
        )
        .optional()?;
    match row {
        Some(mut rec) => {
            rec.bindings = load_bindings(conn, &rec.id)?;
            Ok(Some(rec))
        }
        None => Ok(None),
    }
}

pub fn list_projects(
    conn: &Connection,
    principal: &Principal,
    include_merged: bool,
) -> Result<Vec<ProjectRecord>> {
    let mut known_ids = BTreeSet::new();
    let mut out = Vec::new();
    if has_table(conn, "projects")? {
        let mut all_stmt =
            conn.prepare("SELECT id, status FROM projects ORDER BY updated_at DESC, id")?;
        let rows = all_stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, status) in rows {
            known_ids.insert(id.clone());
            if !include_merged && status == "merged" {
                continue;
            }
            if !can_read_project(principal, &id) {
                continue;
            }
            if let Some(rec) = load_project_row(conn, &id)? {
                out.push(rec);
            }
        }
    }

    // Read-only discovery of unregistered projects with visible historical memory/todos.
    let mut discovered: BTreeMap<String, (String, String)> = BTreeMap::new();
    let merge_ts = |map: &mut BTreeMap<String, (String, String)>,
                    pid: String,
                    min_ts: String,
                    max_ts: String| {
        map.entry(pid)
            .and_modify(|(cur_min, cur_max)| {
                if !min_ts.is_empty() && (cur_min.is_empty() || min_ts < *cur_min) {
                    *cur_min = min_ts.clone();
                }
                if !max_ts.is_empty() && (cur_max.is_empty() || max_ts > *cur_max) {
                    *cur_max = max_ts.clone();
                }
            })
            .or_insert((min_ts, max_ts));
    };
    let sources_json = principal
        .allowed_sources
        .as_ref()
        .map(|s| serde_json::json!(s).to_string());

    if has_table(conn, "agent_materials")? {
        let has_del = has_table(conn, "material_deletions")?;
        let del_sql = if has_del {
            "AND NOT EXISTS (SELECT 1 FROM material_deletions d WHERE d.material_id=agent_materials.id)"
        } else {
            ""
        };
        let mat_sql = format!(
            "SELECT substr(scope, 3),
                    COALESCE(MIN(COALESCE(NULLIF(trim(occurred_at), ''), received_at)), ''),
                    COALESCE(MAX(COALESCE(NULLIF(trim(occurred_at), ''), received_at)), '')
             FROM agent_materials
             WHERE substr(scope, 1, 2) = 'p:'
               AND length(scope) > 2
               AND (?1 IS NULL OR source IN (SELECT value FROM json_each(?1)))
               {del_sql}
             GROUP BY scope"
        );
        let mut stmt = conn.prepare(&mat_sql)?;
        let rows = stmt
            .query_map([sources_json.as_deref()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (pid, min_ts, max_ts) in rows {
            if !known_ids.contains(&pid) && can_read_project(principal, &pid) {
                merge_ts(&mut discovered, pid, min_ts, max_ts);
            }
        }
    }

    if principal.can_read_commitments() && has_table(conn, "agent_todos")? {
        let todo_sql =
            "SELECT substr(t.scope, 3),
                    COALESCE(MIN(COALESCE(json_extract(t.item, '$.created_at'), '')), ''),
                    COALESCE(MAX(COALESCE(json_extract(t.item, '$.updated_at'), json_extract(t.item, '$.created_at'), '')), '')
             FROM agent_todos t
             WHERE substr(t.scope, 1, 2) = 'p:'
               AND length(t.scope) > 2
               AND NOT EXISTS (
                   SELECT 1 FROM agent_todos t2
                   WHERE t2.id = t.id AND ?1 IS NOT NULL
                     AND t2.source NOT IN (SELECT value FROM json_each(?1))
               )
             GROUP BY t.scope";
        let mut stmt = conn.prepare(todo_sql)?;
        let rows = stmt
            .query_map([sources_json.as_deref()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (pid, min_ts, max_ts) in rows {
            if !known_ids.contains(&pid) && can_read_project(principal, &pid) {
                merge_ts(&mut discovered, pid, min_ts, max_ts);
            }
        }
    }

    for (pid, (min_ts, max_ts)) in discovered {
        out.push(ProjectRecord {
            id: pid.clone(),
            display_name: pid,
            status: "active".to_string(),
            manual_notes: String::new(),
            manual_override: false,
            bindings: Vec::new(),
            created_at: min_ts,
            updated_at: max_ts,
        });
    }

    out.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

pub fn get_project(
    conn: &Connection,
    principal: &Principal,
    project_id: &str,
) -> Result<Option<ProjectRecord>> {
    if !can_read_project(principal, project_id) {
        return Err(HandoffError::Forbidden);
    }
    if !has_table(conn, "projects")? {
        return Ok(None);
    }
    Ok(load_project_row(conn, project_id)?)
}

pub fn upsert_project(
    conn: &Connection,
    principal: &Principal,
    id: &str,
    display_name: &str,
    status: Option<&str>,
    manual_notes: Option<&str>,
) -> Result<ProjectRecord> {
    let id = validate_project_id(id)?;
    if !can_write_project(principal, id) {
        return Err(HandoffError::Forbidden);
    }
    let display = display_name.trim();
    if display.is_empty() || display.len() > 256 {
        return Err(HandoffError::Invalid("项目显示名无效"));
    }
    let status_val = match status {
        Some(s) => validate_status(s)?,
        None => "active",
    };
    ensure_project_schema(conn)?;
    let now = to_iso(Utc::now());
    let existing = load_project_row(conn, id)?;
    if let Some(prev) = existing {
        // Respect manual_override: auto upsert must not overwrite manually curated name.
        let new_name = if prev.manual_override {
            prev.display_name.as_str()
        } else {
            display
        };
        let new_status = status.unwrap_or(&prev.status);
        let new_notes = manual_notes.unwrap_or(&prev.manual_notes);
        conn.execute(
            "UPDATE projects SET display_name=?1, status=?2, manual_notes=?3, updated_at=?4 WHERE id=?5",
            params![new_name, new_status, new_notes, now, id],
        )?;
    } else {
        conn.execute(
            "INSERT INTO projects(id, display_name, status, manual_notes, manual_override, created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, 0, ?5, ?5)",
            params![id, display, status_val, manual_notes.unwrap_or(""), now],
        )?;
    }
    load_project_row(conn, id)?.ok_or_else(corrupt)
}

pub fn update_project(
    conn: &Connection,
    principal: &Principal,
    id: &str,
    display_name: Option<&str>,
    status: Option<&str>,
    manual_notes: Option<&str>,
) -> Result<ProjectRecord> {
    let id = validate_project_id(id)?;
    if !can_write_project(principal, id) {
        return Err(HandoffError::Forbidden);
    }
    if let Some(s) = status {
        validate_status(s)?;
    }
    if let Some(n) = display_name {
        let trimmed = n.trim();
        if trimmed.is_empty() || trimmed.len() > 256 {
            return Err(HandoffError::Invalid("项目显示名无效"));
        }
    }
    if let Some(notes) = manual_notes {
        if notes.len() > 65536 {
            return Err(HandoffError::Invalid("项目备注过长"));
        }
    }
    ensure_project_schema(conn)?;
    let now = to_iso(Utc::now());
    if let Some(prev) = load_project_row(conn, id)? {
        let new_name = display_name
            .map(str::trim)
            .unwrap_or(prev.display_name.as_str());
        let new_status = status.unwrap_or(prev.status.as_str());
        let new_notes = manual_notes.unwrap_or(prev.manual_notes.as_str());
        let new_override = prev.manual_override || display_name.is_some();
        conn.execute(
            "UPDATE projects SET display_name=?1, status=?2, manual_notes=?3, manual_override=?4, updated_at=?5 WHERE id=?6",
            params![new_name, new_status, new_notes, new_override as i64, now, id],
        )?;
    } else {
        let new_name = display_name.map(str::trim).unwrap_or(id);
        let new_status = status.unwrap_or("active");
        let new_notes = manual_notes.unwrap_or("");
        let new_override = display_name.is_some();
        conn.execute(
            "INSERT INTO projects(id, display_name, status, manual_notes, manual_override, created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![id, new_name, new_status, new_notes, new_override as i64, now],
        )?;
    }
    load_project_row(conn, id)?.ok_or_else(corrupt)
}

pub fn add_binding(
    conn: &Connection,
    principal: &Principal,
    project_id: &str,
    kind: &str,
    value: &str,
    device_id: &str,
    manual: bool,
) -> Result<ProjectBinding> {
    let project_id = validate_project_id(project_id)?;
    if !can_write_project(principal, project_id) {
        return Err(HandoffError::Forbidden);
    }
    let normalized = match kind {
        "repo" => normalize_repo_fingerprint(value),
        "workspace" => normalize_workspace_path(value),
        "alias" => norm_alias(value),
        _ => {
            return Err(HandoffError::Invalid(
                "绑定类型仅支持 repo、workspace、alias",
            ))
        }
    };
    if normalized.is_empty() {
        return Err(HandoffError::Invalid("绑定值格式无效"));
    }
    let device = device_id.trim();
    if device.len() > 256 || device.chars().any(char::is_control) {
        return Err(HandoffError::Invalid("设备标识无效"));
    }
    ensure_project_schema(conn)?;
    let now = to_iso(Utc::now());
    // Ensure project record exists.
    conn.execute(
        "INSERT OR IGNORE INTO projects(id, display_name, status, manual_notes, manual_override, created_at, updated_at)
         VALUES(?1, ?1, 'active', '', 0, ?2, ?2)",
        params![project_id, now],
    )?;
    let confirmed = if manual { 1i64 } else { 0i64 };
    conn.execute(
        "INSERT INTO project_bindings(project_id, kind, value, normalized, device_id, confirmed, created_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(project_id, kind, normalized, device_id) DO UPDATE SET
           value=excluded.value,
           confirmed=MAX(confirmed, excluded.confirmed)",
        params![project_id, kind, value.trim(), normalized, device, confirmed, now],
    )?;
    if manual {
        conn.execute(
            "UPDATE projects SET manual_override=1, updated_at=?1 WHERE id=?2",
            params![now, project_id],
        )?;
    }
    conn.query_row(
        "SELECT id, project_id, kind, value, normalized, device_id, confirmed, created_at
         FROM project_bindings
         WHERE project_id=?1 AND kind=?2 AND normalized=?3 AND device_id=?4",
        params![project_id, kind, normalized, device],
        |r| {
            Ok(ProjectBinding {
                id: r.get(0)?,
                project_id: r.get(1)?,
                kind: r.get(2)?,
                value: r.get(3)?,
                normalized: r.get(4)?,
                device_id: r.get(5)?,
                confirmed: r.get::<_, i64>(6)? != 0,
                created_at: r.get(7)?,
            })
        },
    )
    .map_err(Into::into)
}

pub fn remove_binding(
    conn: &Connection,
    principal: &Principal,
    project_id: &str,
    binding_id: i64,
) -> Result<bool> {
    let project_id = validate_project_id(project_id)?;
    if !can_write_project(principal, project_id) {
        return Err(HandoffError::Forbidden);
    }
    if !has_table(conn, "project_bindings")? {
        return Ok(false);
    }
    let changed = conn.execute(
        "DELETE FROM project_bindings WHERE id=?1 AND project_id=?2",
        params![binding_id, project_id],
    )?;
    Ok(changed > 0)
}

fn finish_resolution(mut candidates: Vec<ProjectRecord>, reason: &str) -> ProjectResolution {
    match candidates.len() {
        0 => ProjectResolution {
            status: "unmatched".into(),
            match_reason: "none".into(),
            project: None,
            candidates,
        },
        1 => {
            let proj = candidates.pop().unwrap();
            ProjectResolution {
                status: "matched".into(),
                match_reason: reason.into(),
                project: Some(proj),
                candidates: Vec::new(),
            }
        }
        _ => ProjectResolution {
            status: "ambiguous".into(),
            match_reason: reason.into(),
            project: None,
            candidates,
        },
    }
}

/// Strictly scoped project resolution. Never returns or leaks unauthorized projects.
/// Priority:
/// 1. Exact `project_id`
/// 2. Normalized git repo fingerprint (cross-device / clone dir / branch)
/// 3. Same `device_id` normalized workspace path (no repo conflict)
/// 4. Confirmed alias (no repo conflict), or unique exact display_name (no repo conflict)
pub fn resolve_project(
    conn: &Connection,
    principal: &Principal,
    query: &ProjectQuery,
) -> Result<ProjectResolution> {
    if !has_table(conn, "projects")? {
        return Ok(finish_resolution(Vec::new(), "none"));
    }
    let all = list_projects(conn, principal, false)?;
    if all.is_empty() {
        return Ok(finish_resolution(Vec::new(), "none"));
    }

    let q_id = query
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let q_name_raw = query
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let q_repo = query
        .repo
        .as_deref()
        .map(normalize_repo_fingerprint)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            q_name_raw
                .map(normalize_repo_fingerprint)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default();
    let q_ws = query
        .workspace_path
        .as_deref()
        .map(normalize_workspace_path)
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let q_ws_key = workspace_match_key(&q_ws);
    let q_device = query.device_id.as_deref().map(str::trim).unwrap_or("");
    let q_name = q_name_raw.map(norm_alias).unwrap_or_default();

    // Build repo index per project for conflict checks.
    let repos_by_id: BTreeMap<&str, BTreeSet<&str>> = all
        .iter()
        .map(|p| {
            let set = p
                .bindings
                .iter()
                .filter(|b| b.kind == "repo" && !b.normalized.is_empty())
                .map(|b| b.normalized.as_str())
                .collect();
            (p.id.as_str(), set)
        })
        .collect();
    let has_repo_conflict = |pid: &str| -> bool {
        if q_repo.is_empty() {
            return false;
        }
        match repos_by_id.get(pid) {
            Some(repos) if !repos.is_empty() => !repos.contains(q_repo.as_str()),
            _ => false,
        }
    };

    // 1. Exact project_id
    if let Some(id) = q_id {
        let matches: Vec<ProjectRecord> = all.iter().filter(|p| p.id == id).cloned().collect();
        if !matches.is_empty() {
            return Ok(finish_resolution(matches, "project_id"));
        }
    }

    // 2. Normalized git repo fingerprint (cross-device / clone path / branch)
    if !q_repo.is_empty() {
        let matches: Vec<ProjectRecord> = all
            .iter()
            .filter(|p| {
                repos_by_id
                    .get(p.id.as_str())
                    .is_some_and(|repos| repos.contains(q_repo.as_str()))
            })
            .cloned()
            .collect();
        if !matches.is_empty() {
            return Ok(finish_resolution(matches, "repo_fingerprint"));
        }
    }

    // 3. Same device_id normalized workspace path (must not conflict on repo fingerprint)
    if !q_ws.is_empty() {
        let matches: Vec<ProjectRecord> = all
            .iter()
            .filter(|p| {
                !has_repo_conflict(&p.id)
                    && p.bindings.iter().any(|b| {
                        b.kind == "workspace"
                            && b.device_id == q_device
                            && workspace_match_key(&b.normalized) == q_ws_key
                    })
            })
            .cloned()
            .collect();
        if !matches.is_empty() {
            return Ok(finish_resolution(matches, "workspace_path"));
        }
    }

    // 4. Confirmed alias (without repo fingerprint conflict)
    if !q_name.is_empty() {
        let alias_matches: Vec<ProjectRecord> = all
            .iter()
            .filter(|p| {
                !has_repo_conflict(&p.id)
                    && p.bindings.iter().any(|b| {
                        b.kind == "alias" && b.confirmed && norm_alias(&b.normalized) == q_name
                    })
            })
            .cloned()
            .collect();
        if !alias_matches.is_empty() {
            return Ok(finish_resolution(alias_matches, "confirmed_alias"));
        }

        // Exact display_name only when no repo conflict and unambiguous (never merges!).
        let name_matches: Vec<ProjectRecord> = all
            .iter()
            .filter(|p| !has_repo_conflict(&p.id) && norm_alias(&p.display_name) == q_name)
            .cloned()
            .collect();
        if !name_matches.is_empty() {
            return Ok(finish_resolution(name_matches, "display_name"));
        }
    }

    Ok(finish_resolution(Vec::new(), "none"))
}

/// Merge source project into target project transactionally.
/// Callers should wrap this in an IMMEDIATE transaction.
pub fn merge_projects(
    conn: &Connection,
    principal: &Principal,
    source_project_id: &str,
    target_project_id: &str,
) -> Result<ProjectMergeReceipt> {
    let src_id = validate_project_id(source_project_id)?;
    let dst_id = validate_project_id(target_project_id)?;
    if src_id == dst_id {
        return Err(HandoffError::Invalid("不能将项目合并到自身"));
    }
    if !can_merge_projects(principal, src_id, dst_id) {
        return Err(HandoffError::Forbidden);
    }
    ensure_project_schema(conn)?;
    let now = to_iso(Utc::now());

    // Ensure both project rows exist (so implicit p:<id> projects can be merged too).
    conn.execute(
        "INSERT OR IGNORE INTO projects(id, display_name, status, manual_notes, manual_override, created_at, updated_at)
         VALUES(?1, ?1, 'active', '', 0, ?2, ?2)",
        params![src_id, now],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO projects(id, display_name, status, manual_notes, manual_override, created_at, updated_at)
         VALUES(?1, ?1, 'active', '', 0, ?2, ?2)",
        params![dst_id, now],
    )?;
    let src_proj = load_project_row(conn, src_id)?.ok_or_else(corrupt)?;
    let dst_proj = load_project_row(conn, dst_id)?.ok_or_else(corrupt)?;
    if src_proj.status == "merged" {
        return Err(HandoffError::Conflict);
    }

    let src_scope = format!("p:{src_id}");
    let dst_scope = format!("p:{dst_id}");
    let mut moved = MovedRecords {
        source_prev_status: src_proj.status.clone(),
        ..Default::default()
    };

    // 1. agent_materials
    {
        let mut stmt = conn.prepare("SELECT id FROM agent_materials WHERE scope=?1")?;
        moved.material_ids = stmt
            .query_map([&src_scope], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
    }
    if !moved.material_ids.is_empty() {
        conn.execute(
            "UPDATE agent_materials SET scope=?1 WHERE scope=?2",
            params![dst_scope, src_scope],
        )?;
    }

    // 2. agent_todos
    {
        let mut stmt = conn.prepare("SELECT id, version FROM agent_todos WHERE scope=?1")?;
        moved.todo_keys = stmt
            .query_map([&src_scope], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
    }
    if !moved.todo_keys.is_empty() {
        conn.execute(
            "UPDATE agent_todos SET scope=?1 WHERE scope=?2",
            params![dst_scope, src_scope],
        )?;
    }

    // 3. agent_changes (handle UNIQUE(scope, source, operation, session_id, message_id))
    let change_rows: Vec<(i64, String, String, String, Option<String>)> = {
        let mut stmt = conn.prepare(
            "SELECT seq, source, operation, session_id, message_id FROM agent_changes WHERE scope=?1 ORDER BY seq",
        )?;
        let collected = stmt
            .query_map([&src_scope], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    for (seq, source, op, session, msg_id) in change_rows {
        let collides = if let Some(ref mid) = msg_id {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_changes
                 WHERE scope=?1 AND source=?2 AND operation=?3 AND session_id=?4 AND message_id=?5)",
                params![dst_scope, source, op, session, mid],
                |r| r.get::<_, bool>(0),
            )?
        } else {
            false
        };
        if collides {
            let new_mid = format!("merged:{src_id}:{}", msg_id.as_deref().unwrap_or(""));
            conn.execute(
                "UPDATE agent_changes SET scope=?1, message_id=?2 WHERE seq=?3",
                params![dst_scope, new_mid, seq],
            )?;
            moved.renamed_changes.push((seq, msg_id));
        } else {
            conn.execute(
                "UPDATE agent_changes SET scope=?1 WHERE seq=?2",
                params![dst_scope, seq],
            )?;
        }
        moved.change_seqs.push(seq);
    }

    // 4. project_bindings (skip duplicates that already exist on target)
    let src_bindings = load_bindings(conn, src_id)?;
    for b in src_bindings {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM project_bindings
             WHERE project_id=?1 AND kind=?2 AND normalized=?3 AND device_id=?4)",
            params![dst_id, b.kind, b.normalized, b.device_id],
            |r| r.get(0),
        )?;
        if !exists {
            conn.execute(
                "UPDATE project_bindings SET project_id=?1 WHERE id=?2",
                params![dst_id, b.id],
            )?;
            moved.binding_ids.push(b.id);
        }
    }

    // 5. agent_evidence_links (skip exact duplicates already on target)
    let link_rows: Vec<(String, String, String, String, String, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, source, src_kind, src_id, dst_kind, dst_id, relation
             FROM agent_evidence_links WHERE scope=?1",
        )?;
        let collected = stmt
            .query_map([&src_scope], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    for (id, source, sk, si, dk, di, rel) in link_rows {
        let exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_evidence_links
             WHERE scope=?1 AND source=?2 AND src_kind=?3 AND src_id=?4 AND dst_kind=?5 AND dst_id=?6 AND relation=?7)",
            params![dst_scope, source, sk, si, dk, di, rel],
            |r| r.get(0),
        )?;
        if !exists {
            conn.execute(
                "UPDATE agent_evidence_links SET scope=?1 WHERE id=?2",
                params![dst_scope, id],
            )?;
            moved.link_ids.push(id);
        }
    }

    // 6. Move semantic_vectors scope (if table exists) and invalidate both project summaries
    if has_table(conn, "semantic_vectors")? {
        let mut stmt = conn.prepare("SELECT kind, ref_id FROM semantic_vectors WHERE scope=?1")?;
        let keys = stmt
            .query_map([&src_scope], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !keys.is_empty() {
            conn.execute(
                "UPDATE semantic_vectors SET scope=?1 WHERE scope=?2",
                params![dst_scope, src_scope],
            )?;
            moved.vector_keys = keys;
        }
    }
    invalidate_project_summary(conn, &src_scope, &now)?;
    invalidate_project_summary(conn, &dst_scope, &now)?;

    // Mark source as merged
    conn.execute(
        "UPDATE projects SET status='merged', updated_at=?1 WHERE id=?2",
        params![now, src_id],
    )?;
    conn.execute(
        "UPDATE projects SET updated_at=?1 WHERE id=?2",
        params![now, dst_id],
    )?;

    let moved_json = serde_json::to_string(&moved).map_err(|_| corrupt())?;
    conn.execute(
        "INSERT INTO project_merges(source_project_id, target_project_id, source_display_name, target_display_name, merged_at, undone_at, moved_json)
         VALUES(?1, ?2, ?3, ?4, ?5, NULL, ?6)",
        params![src_id, dst_id, src_proj.display_name, dst_proj.display_name, now, moved_json],
    )?;
    let merge_id = conn.last_insert_rowid();

    Ok(ProjectMergeReceipt {
        merge_id,
        source_project_id: src_id.to_owned(),
        target_project_id: dst_id.to_owned(),
        source_display_name: src_proj.display_name,
        target_display_name: dst_proj.display_name,
        merged_at: now,
        undone_at: None,
        moved_materials: moved.material_ids.len(),
        moved_todos: moved.todo_keys.len(),
        moved_changes: moved.change_seqs.len(),
        moved_bindings: moved.binding_ids.len(),
        moved_links: moved.link_ids.len(),
    })
}

/// Undo a previous project merge, restoring ONLY records recorded in `moved_json`.
/// Records created in the target project after the merge are left untouched.
pub fn undo_project_merge(
    conn: &Connection,
    principal: &Principal,
    merge_id: i64,
) -> Result<ProjectMergeReceipt> {
    if !has_table(conn, "project_merges")? {
        return Err(HandoffError::Invalid("无此合并记录"));
    }
    let row = conn
        .query_row(
            "SELECT source_project_id, target_project_id, source_display_name, target_display_name, merged_at, undone_at, moved_json
             FROM project_merges WHERE id=?1",
            [merge_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                ))
            },
        )
        .optional()?
        .ok_or(HandoffError::Invalid("无此合并记录"))?;
    let (src_id, dst_id, src_name, dst_name, merged_at, undone_at, moved_json) = row;
    if !can_merge_projects(principal, &src_id, &dst_id) {
        return Err(HandoffError::Forbidden);
    }
    if undone_at.is_some() {
        return Err(HandoffError::Conflict);
    }
    let moved: MovedRecords = serde_json::from_str(&moved_json).map_err(|_| corrupt())?;
    let src_scope = format!("p:{src_id}");
    let dst_scope = format!("p:{dst_id}");

    // Restore materials
    for mid in &moved.material_ids {
        conn.execute(
            "UPDATE agent_materials SET scope=?1 WHERE id=?2 AND scope=?3",
            params![src_scope, mid, dst_scope],
        )?;
    }
    // Restore todos
    for (tid, ver) in &moved.todo_keys {
        conn.execute(
            "UPDATE agent_todos SET scope=?1 WHERE id=?2 AND version=?3 AND scope=?4",
            params![src_scope, tid, ver, dst_scope],
        )?;
    }
    // Restore changes (including any renamed message_ids)
    let renamed_map: BTreeMap<i64, &Option<String>> =
        moved.renamed_changes.iter().map(|(s, m)| (*s, m)).collect();
    for seq in &moved.change_seqs {
        if let Some(orig_mid) = renamed_map.get(seq) {
            conn.execute(
                "UPDATE agent_changes SET scope=?1, message_id=?2 WHERE seq=?3 AND scope=?4",
                params![src_scope, orig_mid.as_deref(), seq, dst_scope],
            )?;
        } else {
            conn.execute(
                "UPDATE agent_changes SET scope=?1 WHERE seq=?2 AND scope=?3",
                params![src_scope, seq, dst_scope],
            )?;
        }
    }
    // Restore bindings
    for bid in &moved.binding_ids {
        conn.execute(
            "UPDATE project_bindings SET project_id=?1 WHERE id=?2 AND project_id=?3",
            params![src_id, bid, dst_id],
        )?;
    }
    // Restore evidence links
    for lid in &moved.link_ids {
        conn.execute(
            "UPDATE agent_evidence_links SET scope=?1 WHERE id=?2 AND scope=?3",
            params![src_scope, lid, dst_scope],
        )?;
    }

    // Restore semantic_vectors scope and invalidate both project summaries
    let now = to_iso(Utc::now());
    if has_table(conn, "semantic_vectors")? {
        for (kind, ref_id) in &moved.vector_keys {
            conn.execute(
                "UPDATE semantic_vectors SET scope=?1 WHERE kind=?2 AND ref_id=?3 AND scope=?4",
                params![src_scope, kind, ref_id, dst_scope],
            )?;
        }
    }
    invalidate_project_summary(conn, &src_scope, &now)?;
    invalidate_project_summary(conn, &dst_scope, &now)?;

    let prev_status = if moved.source_prev_status.is_empty() {
        "active"
    } else {
        moved.source_prev_status.as_str()
    };
    conn.execute(
        "UPDATE projects SET status=?1, updated_at=?2 WHERE id=?3",
        params![prev_status, now, src_id],
    )?;
    conn.execute(
        "UPDATE project_merges SET undone_at=?1 WHERE id=?2",
        params![now, merge_id],
    )?;

    Ok(ProjectMergeReceipt {
        merge_id,
        source_project_id: src_id,
        target_project_id: dst_id,
        source_display_name: src_name,
        target_display_name: dst_name,
        merged_at,
        undone_at: Some(now),
        moved_materials: moved.material_ids.len(),
        moved_todos: moved.todo_keys.len(),
        moved_changes: moved.change_seqs.len(),
        moved_bindings: moved.binding_ids.len(),
        moved_links: moved.link_ids.len(),
    })
}
