//! Shared MCP HTTP (`/mcp`) and Skill HTTP (`/api/skill/*`) tool registry.

use crate::AppState;
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use memobaton_core::access::ReadPolicy;
use memobaton_core::handoff::{HandoffError, TURN_LIMIT};
use memobaton_core::ops;
use memobaton_core::plugin_contract::SelectionPreferences;
use memobaton_core::rules::{self, RulesError, RulesPatch};
use memobaton_core::semantic::{self, DEFAULT_RRF_K};
use memobaton_core::store::{generate_uuid_v4, FeedItem, FeedQuery, Principal, StoreError};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

const AUTH_CHALLENGE: &str = "Bearer";

#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: fn() -> Value,
    pub allowed: fn(Option<&Principal>) -> bool,
}

pub fn tool_registry() -> &'static [ToolSpec] {
    &[
        ToolSpec {
            name: "get_my_permissions",
            description: "Read current identity, scopes, non_project_visibility, allowed_tools, and active sync_policy. Call on initial setup, whenever initialize or _memobaton_update reports a change or pending sync task, on 403, or when checking permissions (never write test dialogues).",
            parameters: || {
                json!({
                    "type": "object",
                    "properties": {
                        "lang": { "type": "string" },
                        "known_policy_version": { "type": "string" }
                    }
                })
            },
            allowed: |_p| true,
        },
        ToolSpec {
            name: "ack_sync_status",
            description: "Acknowledge the current policy, scheduled reporting setup (mode=\"scheduled\", schedule_confirmed=true), or initial history backfill (mode=\"initial_history_backfill\", session_index_complete=true). Only declare a complete session index if the client can enumerate it.",
            parameters: || json!({
                "type": "object",
                "properties": {
                    "known_policy_version": { "type": "string" },
                    "session_index_complete": { "type": "boolean" },
                    "mode": { "type": "string", "enum": ["policy", "initial_history_backfill", "scheduled"] },
                    "schedule_confirmed": { "type": "boolean" },
                    "applied_schedule_times": { "type": "array", "items": { "type": "string" } }
                },
                "additionalProperties": false
            }),
            allowed: |p| p.is_some(),
        },
        ToolSpec {
            name: "recall",
            description: "Search authorized memories by category: Project (project:read) searches all projects and Agent conversations; Real-world Activity (activity:read) searches unified personal timeline memories; Profile (profile:read) searches profile summaries; Transcript segments require transcript:read.",
            parameters: || {
                json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "hybrid": { "type": "boolean", "description": "Include semantic matches when available (default true). Set false for literal matches only." },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                        "offset": { "type": "integer", "minimum": 0 },
                        "recent_turns": { "type": "integer", "minimum": 1, "maximum": 100 },
                        "source": { "type": "string" },
                        "kind": { "type": "string" },
                        "project_id": { "type": "string" },
                        "mode": { "type": "string", "description": "recent, dialogue, or user_inputs." },
                        "order": { "type": "string", "enum": ["asc", "desc"] },
                        "since": { "type": "string", "format": "date-time" },
                        "until": { "type": "string", "format": "date-time" },
                        "agent": { "type": "string", "description": "Server-bound token/agent identity filter." },
                        "session_id": { "type": "string" },
                        "cursor": { "type": "string" },
                        "known_policy_version": { "type": "string" }
                    }
                })
            },
            allowed: |p| {
                let policy = ReadPolicy::from_optional_principal(p);
                policy.can_read_projects || policy.can_read_activity || policy.can_read_profile || policy.can_read_transcripts
            },
        },
        ToolSpec {
            name: "get_recent_focus",
            description: "Read the 14-day cross-scene recent focus summary (requires activity:read).",
            parameters: || json!({ "type": "object", "properties": {} }),
            allowed: |p| ReadPolicy::from_optional_principal(p).can_read_activity,
        },
        ToolSpec {
            name: "get_profile",
            description: "Read user memory profile: optional LLM-synthesized summary plus per-source facts (filterable by `source` or `agent` name/id so it works without LLM) and confirmed people/glossary background. Requires profile:read.",
            parameters: || json!({
                "type": "object",
                "properties": {
                    "source": { "type": "string", "description": "Optional source filter (e.g. 'owner', 'agent:2', or agent token name)." },
                    "agent": { "type": "string", "description": "Alias for source filter." }
                }
            }),
            allowed: |p| ReadPolicy::from_optional_principal(p).can_read_profile,
        },
        ToolSpec {
            name: "upsert_profile",
            description: "Save or update a long-term user profile fact under your own Agent source (never overwrites other sources or owner-confirmed facts). Requires profile:write.",
            parameters: || json!({
                "type": "object",
                "required": ["category", "fact_key", "statement"],
                "properties": {
                    "category": { "type": "string", "enum": ["preference", "identity", "background", "workflow", "constraint", "note"] },
                    "fact_key": { "type": "string", "maxLength": 80 },
                    "statement": { "type": "string", "maxLength": 500 }
                }
            }),
            allowed: |p| p.is_none_or(Principal::can_write_profile),
        },
        ToolSpec {
            name: "get_transcripts",
            description: "List or search authorized raw transcript segments (transcript:read, non-project sources only). No audio playback.",
            parameters: || {
                json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                        "offset": { "type": "integer", "minimum": 0 },
                        "source": { "type": "string" }
                    }
                })
            },
            allowed: |p| ReadPolicy::from_optional_principal(p).can_read_transcripts,
        },
        ToolSpec {
            name: "get_conversation",
            description: "Fetch a memory with transcript segments. Requires both memory and transcript access to the source outside project grants.",
            parameters: || {
                json!({
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "description": "Memory ID (e.g. m:12 or 12)" }
                    },
                    "required": ["id"]
                })
            },
            allowed: |p| {
                let policy = ReadPolicy::from_optional_principal(p);
                policy.can_read_activity && policy.can_read_transcripts
            },
        },
        ToolSpec {
            name: "get_status",
            description: "Return core runtime status and counts.",
            parameters: || json!({ "type": "object", "properties": {} }),
            allowed: |p| ReadPolicy::from_optional_principal(p).can_read_system,
        },
        ToolSpec {
            name: "report",
            description: "Report user text and public reply with stable session_id, message_id, occurred_at, and a short session_title. Pass project_id and/or repo/workspace_path for project work (server matches/creates project without LLM); omit them only for general non-project chats. Redact concrete secrets as [REDACTED] and omit reasoning—never skip whole sessions over config, code, or error discussions. Never write test dialogues.",
            parameters: || project_schema(json!({
                "text":{"type":"string"},
                "session_id":{"type":"string"},
                "session_title":{"type":"string","maxLength":160,"description":"Short human-readable title for this session (10-20 chars preferred)."},
                "repo":{"type":"string","description":"Git remote URL or owner/repo for automatic project matching/creation without LLM."},
                "workspace_path":{"type":"string","description":"Local project workspace directory path for automatic project matching/creation."},
                "project_name":{"type":"string","description":"Human-readable project name when creating a new project."},
                "device_id":{"type":"string","description":"Optional device identifier for workspace binding."},
                "occurred_at":{"type":"string","format":"date-time"},
                "source":{"type":"string","description":"Description only, never writer identity"},
                "turn":{"type":"object","required":["user"],"additionalProperties":false,"properties":{"source":{"enum":["original","paraphrase"],"description":"Optional; defaults to original."},"user":{"type":"string","maxLength":TURN_LIMIT},"reply":{"type":"string","maxLength":TURN_LIMIT,"description":"Only the reply shown to the user, never internal reasoning"},"id":{"type":"string"}}},
                "items":{"type":"array","description":"Optional structured supplement; omitted by default in D6 pure-turn reporting.","items":{"type":"object","required":["type","topic_key","statement"],"properties":{
                    "type":{"enum":["decision","progress","next","suggestion"]},"topic_key":{"type":"string","description":"Optional stable topic key"},
                    "statement":{"type":"string"},"event_at":{"type":"string","format":"date-time"},"condition":{"type":"string"}
                }}}
            }),&[]),
            allowed: |p| p.is_some_and(Principal::can_report),
        },
        ToolSpec {
            name: "get_handoff",
            description: "Resume by project_id from get_my_permissions.projects. Clarify ambiguous matches. Compare requirements, next, progress.open_todos (id/version), older_user_inputs and recent_turns. history_sample.incomplete flags partial coverage. Stop searching when supported. Only for relevant gaps use get_evidence or targeted recall, paging backward with mode=recent, order=desc, cursor=turns_cursor in the same scope if needed.",
            parameters: || project_schema(json!({"requirement_offset":{"type":"integer","minimum":0},"recent_limit":{"type":"integer","minimum":1,"maximum":200},"agent":{"type":"string"},"session_id":{"type":"string"}}), &[]),
            allowed: |p| p.is_some_and(Principal::can_read_projects),
        },
        ToolSpec {
            name: "get_evidence",
            description: "Look up original input and reported facts for one material in its project.",
            parameters: || project_schema(json!({}), &["material_id"]),
            allowed: |p| p.is_some_and(Principal::can_read_projects),
        },
        ToolSpec {
            name: "query_facts",
            description: "Search authorized facts within a project.",
            parameters: || project_schema(json!({"query":{"type":"string"},"source":{"type":"string"},"condition":{"type":"string"},"topic_key":{"type":"string"}}),&[]),
            allowed: |p| p.is_some_and(Principal::can_read_projects),
        },
        ToolSpec {
            name: "list_changes",
            description: "Read changes after a cursor in the same project.",
            parameters: || project_schema(json!({}),&[]),
            allowed: |p| p.is_some_and(|p| p.can_read_projects() || p.can_read_commitments()),
        },
        ToolSpec {
            name: "list_todos",
            description: "List authorized tasks, optionally for one project. Reuse get_handoff.progress.open_todos when current. Refresh on conflict.",
            parameters: || project_schema(json!({"status":{"enum":["all","open","done"]}}), &[]),
            allowed: |p| p.is_some_and(Principal::can_read_commitments),
        },
        ToolSpec {
            name: "create_todo",
            description: "Before creating an explicitly requested task, if authorized, compare open list_todos in the same scope by intent and evidence. Reuse an existing task only for the same obligation. Ask when uncertain. Use stable message_id and optional report material_id. Verify todo.id and version.",
            parameters: || project_schema(json!({"title":{"type":"string"},"due":{"type":"string"},"notes":{"type":"string"}}), &["title"]),
            allowed: |p| p.is_some_and(|p|p.has_scope("commitments:write")),
        },
        ToolSpec {
            name: "update_todo",
            description: "Use the target task id and integer version from list_todos.items or get_handoff.progress.open_todos in the same project_id. Supply a change (status, title, due or notes). To close verified work set status=done and link the report material_id. Check todo.id, status and version. On conflict re-read the task.",
            parameters: || project_schema(json!({"id":{"type":"string"},"status":{"enum":["open","done"]},"title":{"type":"string"},"due":{"type":["string","null"]},"version":{"type":"integer"},"notes":{"type":"string"}}), &["id","version"]),
            allowed: |p| p.is_some_and(|p|p.can_read_commitments() && p.has_scope("commitments:write")),
        },
        ToolSpec {
            name: "list_agent_conversations",
            description: "List received sessions in one project or authorized non-project context (own inbox by default unless cross-source/allowed_sources granted). Pass session_id (or topic) to read chronological turns across authorized agents, optionally narrowed by agent. client_sessions checks your own index only, never proves full synchronization.",
            parameters: ||project_schema(json!({"agent":{"type":"string"},"session_id":{"type":"string"},"topic":{"type":"string"},"since":{"type":"string","format":"date-time"},"client_sessions":{"type":"array","maxItems":2000,"items":{"type":"object","required":["session_id"],"properties":{"session_id":{"type":"string"}}}},"index_complete":{"type":"boolean"}}), &[]),
            allowed: |p|p.is_some_and(Principal::can_read_projects),
        },
        ToolSpec {
            name: "list_project_history",
            description: "List visible projects or pass project_id for reports in reverse receipt order.",
            parameters: ||project_schema(json!({"query":{"type":"string"}}), &[]),
            allowed: |p|p.is_some_and(Principal::can_read_projects),
        },
        ToolSpec {
            name: "resolve_entity",
            description: "Resolve an authorized project by exact name, project ID, git repo fingerprint, or workspace path.",
            parameters: || project_schema(json!({"name":{"type":"string"},"repo":{"type":"string"},"workspace_path":{"type":"string"},"device_id":{"type":"string"},"kind":{"enum":["project"]}}), &[]),
            allowed: |p| p.is_some_and(Principal::can_read_projects),
        },
        ToolSpec {
            name: "list_linked_evidence",
            description: "List visible evidence links in either direction.",
            parameters: ||project_schema(json!({"kind":{"enum":["material","fact"]},"id":{"type":"string"}}), &["kind","id"]),
            allowed: |p|p.is_some_and(Principal::can_read_projects),
        },
        ToolSpec {
            name: "link_evidence",
            description: "Link visible materials or facts within a project. Links do not certify truth.",
            parameters: ||project_schema(json!({"src_kind":{"enum":["material","fact"]},"src_id":{"type":"string"},"dst_kind":{"enum":["material","fact"]},"dst_id":{"type":"string"},"relation":{"type":"string","maxLength":64},"note":{"type":"string","maxLength":1000}}), &["src_kind","src_id","dst_kind","dst_id"]),
            allowed: |p|p.is_some_and(|p|p.can_read_projects() && p.can_write_projects()),
        },
        ToolSpec {
            name: "search_transcript",
            description: "Search authorized transcript segments by source (transcript:read, non-project sources only).",
            parameters: ||json!({"type":"object","properties":{"query":{"type":"string"},"source":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":100},"offset":{"type":"integer","minimum":0}},"required":[]}),
            allowed: |p|ReadPolicy::from_optional_principal(p).can_read_transcripts,
        },
        ToolSpec {
            name: "search_memories",
            description: "Search organized memories only, excluding raw transcripts.",
            parameters: ||json!({"type":"object","properties":{"query":{"type":"string"},"source":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":100},"offset":{"type":"integer","minimum":0},"kind":{"type":"string"}},"required":[]}),
            allowed: owner,
        },
        ToolSpec {
            name: "get_settings",
            description: "Inspect runtime, host and plugin settings without secrets.",
            parameters: ||json!({"type":"object","properties":{},"required":[]}),
            allowed: owner,
        },
        ToolSpec {
            name: "get_organize_status",
            description: "Inspect organization queue and checkpoints.",
            parameters: ||json!({"type":"object","properties":{},"required":[]}),
            allowed: owner,
        },
        ToolSpec {
            name: "organize_now",
            description: "Queue manual organization using the already authorized model. Queued does not mean completed.",
            parameters: ||json!({"type":"object","properties":{},"required":[]}),
            allowed: owner,
        },
        ToolSpec {
            name: "list_failed_materials",
            description: "List failed audio transcriptions by ID.",
            parameters: ||json!({"type":"object","properties":{},"required":[]}),
            allowed: owner,
        },
        ToolSpec {
            name: "retry_material",
            description: "Requeue a failed audio transcription by ID.",
            parameters: ||json!({"type":"object","properties":{"material_id":{"type":"integer","minimum":1}},"required":["material_id"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "get_connection_options",
            description: "List available Agent transports and common grant options.",
            parameters: ||json!({"type":"object","properties":{},"required":[]}),
            allowed: owner,
        },
        ToolSpec {
            name: "list_connections",
            description: "List connection metadata and revocation state without credentials.",
            parameters: ||json!({"type":"object","properties":{},"required":[]}),
            allowed: owner,
        },
        ToolSpec {
            name: "list_agent_grants",
            description: "List current Agent grants, scopes and source restrictions.",
            parameters: ||json!({"type":"object","properties":{},"required":[]}),
            allowed: owner,
        },
        ToolSpec {
            name: "revoke_connection",
            description: "Revoke an ordinary connection after user confirmation, by name and token ID.",
            parameters: ||json!({"type":"object","properties":{"name":{"type":"string"},"token_id":{"type":"integer"},"confirm":{"const":true}},"required":["name","token_id","confirm"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "list_oauth_clients",
            description: "List live OAuth client registrations without approval secrets.",
            parameters: ||json!({"type":"object","properties":{},"required":[]}),
            allowed: owner,
        },
        ToolSpec {
            name: "delete_oauth_client",
            description: "Revoke one OAuth client and all of its credentials after user confirmation.",
            parameters: ||json!({"type":"object","properties":{"client_id":{"type":"string"},"confirm":{"const":true}},"required":["client_id","confirm"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "memory_history",
            description: "Inspect current organized memory, version and reversible edits.",
            parameters: ||json!({"type":"object","properties":{"memory_id":{"type":"string"},"before_edit_id":{"type":"integer"},"limit":{"type":"integer"}},"required":["memory_id"]}),
            allowed: owner,
        },
        ToolSpec {
            name:"confirm_fact",
            description:"After user confirmation, confirm or reject one fact at a known version. This does not change other facts or execution authority.",
            parameters:|| project_schema(json!({"fact_id":{"type":"string"},"version":{"type":"integer"},"action":{"enum":["confirm","reject"]},"confirm":{"const":true},"note":{"type":"string"}}),&["fact_id","version","confirm"]),
            allowed:|p|p.is_some_and(|p|p.can_read_projects() && p.can_write_projects() && (p.is_owner() || p.has_scope("review:manage"))),
        },
        ToolSpec {
            name:"update_fact",
            description:"Revise the statement of your own proposed fact with a reason. Original wording stays in evidence.",
            parameters:|| project_schema(json!({"fact_id":{"type":"string"},"version":{"type":"integer"},"statement":{"type":"string"},"reason":{"type":"string"}}),&["fact_id","version","statement","reason"]),
            allowed:|p|p.is_some_and(|p|p.can_read_projects() && p.can_write_projects()),
        },
        ToolSpec {
            name:"update_memory",
            description:"Revise organized memory after checking memory_history. Give a reason. next_steps applies to activities only. Transcript review requires the personal console.",
            parameters:||{
            let mut props=json!({"memory_id":{"type":"string"},"version":{"type":"integer"},"reason":{"type":"string"},"text":{"type":"string"},"title":{"type":"string"}});
            props["reviewed_transcript"]=json!({"type":"boolean","const":false,"description":"Only a personal console can confirm a transcript."});
            for key in ["my_todos","their_commitments","decisions","next_steps"]{props[key]=json!({"type":"array","items":{"type":"string"}});}
            json!({"type":"object","properties":props,"required":["memory_id","version","reason"]})
        },
        allowed:owner,
        },
        ToolSpec {
            name: "revert_memory",
            description: "Restore the snapshot before an edit after explicit user confirmation.",
            parameters: ||json!({"type":"object","properties":{"memory_id":{"type":"string"},"edit_id":{"type":"integer"},"version":{"type":"integer"},"confirm":{"const":true}},"required":["memory_id","edit_id","version","confirm"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "list_commitments",
            description: "List commitments from organized memories. Project tasks use list_todos.",
            parameters: ||json!({"type":"object","properties":{"category":{"enum":["my_todos","their_commitments","decisions","next"]},"status":{"enum":["open","done","all"]},"source":{"type":"string"},"offset":{"type":"integer"},"limit":{"type":"integer"}}}),
            allowed: |p|ReadPolicy::from_optional_principal(p).can_read_commitments,
        },
        ToolSpec {
            name: "set_commitment_done",
            description: "Complete or reopen an extracted item using the exact key from list_commitments.",
            parameters: ||json!({"type":"object","properties":{"category":{"type":"string"},"item_key":{"type":"string"},"memory_id":{"type":"string"},"done":{"type":"boolean"}},"required":["memory_id","category","item_key","done"]}),
            allowed: |p|ReadPolicy::from_optional_principal(p).can_read_commitments && p.is_some_and(|p|p.has_scope("commitments:write")),
        },
        ToolSpec {
            name: "list_sources",
            description: "Count stored memory and transcript records per authorized source.",
            parameters: ||json!({"type":"object","properties":{"since":{"type":"string","format":"date-time"},"limit":{"type":"integer"},"offset":{"type":"integer"}}}),
            allowed: |p|p.is_some_and(|p|p.is_owner() || (p.scopes.iter().any(|s|s=="system:read"||s=="admin") && !p.scopes.iter().any(|s|s.starts_with("project:")))),
        },
        ToolSpec {
            name: "delete_fact",
            description: "Soft-delete a proposed fact (owner or caller's own fact with delete:own).",
            parameters: || project_schema(json!({"fact_id":{"type":"string"},"reason":{"type":"string"}}), &["fact_id"]),
            allowed: |p| p.is_some_and(|p| p.is_owner() || (p.has_scope("delete:own") && p.can_read_projects())),
        },
        ToolSpec {
            name: "delete_memory",
            description: "Soft-delete an organized memory (owner only, reversible via restore_memory).",
            parameters: || json!({"type":"object","properties":{"memory_id":{"type":"string"},"reason":{"type":"string"}},"required":["memory_id"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "restore_memory",
            description: "Restore a soft-deleted organized memory (owner only).",
            parameters: || json!({"type":"object","properties":{"memory_id":{"type":"string"}},"required":["memory_id"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "delete_material",
            description: "Soft-delete an agent material record (owner only, reversible via restore_material).",
            parameters: || project_schema(json!({"reason":{"type":"string"}}), &["material_id"]),
            allowed: owner,
        },
        ToolSpec {
            name: "restore_material",
            description: "Restore a soft-deleted agent material record (owner only).",
            parameters: || project_schema(json!({}), &["material_id"]),
            allowed: owner,
        },
        ToolSpec {
            name: "rename_project",
            description: "Rename a project display name while keeping its stable ID.",
            parameters: || project_schema(json!({"display_name":{"type":"string"}}), &["project_id","display_name"]),
            allowed: |p| p.is_some_and(|p| p.is_owner() || p.has_scope("memory:write")),
        },
        ToolSpec {
            name: "merge_projects",
            description: "Merge source_project_id into target_project_id (requires authorization on both projects).",
            parameters: || json!({"type":"object","properties":{"source_project_id":{"type":"string"},"target_project_id":{"type":"string"}},"required":["source_project_id","target_project_id"]}),
            allowed: |p| p.is_some_and(|p| p.is_owner() || p.has_scope("memory:write")),
        },
        ToolSpec {
            name: "get_health",
            description: "Inspect operational health checks and active alerts.",
            parameters: || json!({"type":"object","properties":{"include_resolved":{"type":"boolean"}}}),
            allowed: owner,
        },
        ToolSpec {
            name: "respond_health",
            description: "Acknowledge or snooze a health alert with optimistic version checking.",
            parameters: || json!({"type":"object","properties":{"id":{"type":"string"},"version":{"type":"integer"},"action":{"enum":["ack","snooze"]},"snooze_minutes":{"type":"integer"}},"required":["id","version","action"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "get_admin_log",
            description: "List admin audit log entries (newest first).",
            parameters: || json!({"type":"object","properties":{"limit":{"type":"integer","minimum":1,"maximum":200},"offset":{"type":"integer","minimum":0}}}),
            allowed: owner,
        },
        ToolSpec {
            name: "update_connection",
            description: "Update a token's scopes, allowed_sources, or display_name without rotating its secret.",
            parameters: || json!({"type":"object","properties":{"token_id":{"type":"integer"},"scopes":{"type":"array","items":{"type":"string"}},"allowed_sources":{"type":["array","null"],"items":{"type":"string"}},"display_name":{"type":"string"}},"required":["token_id"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "rotate_connection",
            description: "Rotate an active token's secret while preserving its scopes and source restrictions.",
            parameters: || json!({"type":"object","properties":{"token_id":{"type":"integer"},"confirm":{"const":true}},"required":["token_id","confirm"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "get_organization_rules",
            description: "Read current organization rules (project_organize, voice_summarize, mcp_guidance).",
            parameters: || json!({"type":"object","properties":{"history":{"type":"boolean"},"limit":{"type":"integer"}}}),
            allowed: owner,
        },
        ToolSpec {
            name: "save_organization_rules",
            description: "Update or reset organization rules with optimistic version check. Rules never expand token permissions.",
            parameters: || json!({"type":"object","properties":{"expected_version":{"type":"integer"},"project_organize":{"type":"string"},"voice_summarize":{"type":"string"},"mcp_guidance":{"type":"object"},"reset":{"type":"boolean"},"key":{"type":"string"},"reason":{"type":"string"}},"required":["expected_version"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "set_general",
            description: "Update general settings such as low_power, organize_settle_secs, or listening_paused.",
            parameters: || json!({"type":"object","properties":{"low_power":{"type":"boolean"},"organize_settle_secs":{"type":"integer","minimum":0,"maximum":3600},"listening_paused":{"type":"boolean"},"listening_paused_reason":{"type":"string"}}}),
            allowed: owner,
        },
        ToolSpec {
            name: "plan_components",
            description: "Plan compatible local/remote component candidates for this host using privacy/consent gating.",
            parameters: || json!({"type":"object","properties":{"capability_id":{"type":"string"},"power_preference":{"enum":["low_power","balanced","performance"]},"allow_remote_fallback":{"type":"boolean"},"cloud_consent":{"type":"boolean"},"preferred_components":{"type":"array","items":{"type":"string"}}}}),
            allowed: owner,
        },
        ToolSpec {
            name: "list_devices",
            description: "List registered recording devices and their active/removed status.",
            parameters: || json!({"type":"object","properties":{}}),
            allowed: owner,
        },
        ToolSpec {
            name: "remove_device",
            description: "Remove/revoke a registered recording device by ID.",
            parameters: || json!({"type":"object","properties":{"device_id":{"type":"string"},"confirm":{"const":true}},"required":["device_id","confirm"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "pause_listening",
            description: "Pause or resume recording ingestion globally.",
            parameters: || json!({"type":"object","properties":{"paused":{"type":"boolean"},"reason":{"type":"string"}},"required":["paused"]}),
            allowed: owner,
        },
        ToolSpec {
            name: "forget_voiceprint",
            description: "Delete a stored voiceprint profile by ID or speaker label.",
            parameters: || json!({"type":"object","properties":{"id_or_label":{"type":"string"},"confirm":{"const":true}},"required":["id_or_label","confirm"]}),
            allowed: owner,
        },
    ]
}

fn project_schema(extra: Value, required: &[&str]) -> Value {
    let mut props = json!({
        "project_id":{"type":"string","description":"Project ID (reuse from get_my_permissions.projects or pass a clean repo/folder name). For report, passing repo or workspace_path also auto-matches/creates the project. Omit project_id, repo, and workspace_path only for general non-project chats."},
        "material_id":{"type":"string"},"message_id":{"type":"string"},
        "cursor":{"type":"string"},"limit":{"type":"integer","minimum":1,"maximum":100},
        "known_policy_version":{"type":"string"}
    });
    props
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    json!({"type":"object","properties":props,"required":required})
}

fn find_tool(name: &str) -> Option<&'static ToolSpec> {
    tool_registry().iter().find(|t| t.name == name)
}

fn owner(p: Option<&Principal>) -> bool {
    p.is_some_and(Principal::is_owner)
}
fn available(state: &AppState, p: Option<&Principal>, t: &ToolSpec) -> bool {
    let Some(actor) = p else {
        return false;
    };
    if !(t.allowed)(p) {
        return false;
    }
    match t.name {
        "confirm_fact" | "update_fact" | "report" | "create_todo" | "update_todo"
        | "link_evidence" | "delete_fact" | "rename_project" | "merge_projects" => {
            !state.store.read_only
                && actor
                    .allowed_sources
                    .as_ref()
                    .is_none_or(|v| v.contains(&format!("agent:{}", actor.id)))
        }
        "retry_material" => {
            !state.store.read_only
                && state.plugins.is_enabled("transcription")
                && !state.plugins.is_low_power()
        }
        "list_failed_materials" => state.plugins.is_enabled("transcription"),
        "organize_now" => {
            !state.store.read_only && !state.organizer.is_paused() && state.is_llm_configured()
        }
        "set_commitment_done"
        | "update_memory"
        | "revert_memory"
        | "delete_memory"
        | "restore_memory"
        | "delete_material"
        | "restore_material"
        | "revoke_connection"
        | "update_connection"
        | "rotate_connection"
        | "respond_health"
        | "save_organization_rules"
        | "set_general"
        | "remove_device"
        | "pause_listening"
        | "forget_voiceprint" => !state.store.read_only,
        "list_oauth_clients" | "delete_oauth_client" => !crate::oauth::issuers(state).is_empty(),
        _ => true,
    }
}
pub(crate) fn allowed_names(state: &AppState, p: Option<&Principal>) -> Vec<&'static str> {
    allowed_tools_for(state, p).iter().map(|t| t.name).collect()
}
fn allowed_tools_for(state: &AppState, principal: Option<&Principal>) -> Vec<&'static ToolSpec> {
    // Keep discovery focused for ordinary project grants. Explicit calls still
    // go through available(), including source restrictions and read-only mode.
    if principal.is_some_and(|p| {
        p.scopes.iter().any(|s| s.starts_with("project:"))
            && p.scopes.iter().all(|s| s.starts_with("project:") || matches!(
                s.as_str(), "memory:read" | "memory:write" | "commitments:read" | "commitments:write"
            ))
    }) {
        return [
            "get_my_permissions", "get_handoff", "report", "recall", "get_evidence",
            "list_todos", "create_todo", "update_todo",
        ].into_iter().filter_map(find_tool).filter(|t| available(state, principal, t)).collect();
    }
    tool_registry().iter().filter(|t| available(state, principal, t)).collect()
}

fn extract_bearer(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get("authorization")?.to_str().ok()?;
    let (scheme, value) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = value.trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

fn auth_error(status: StatusCode, code: &str, message: &str) -> Response {
    let mut resp = (
        status,
        Json(json!({
            "error": message,
            "code": code,
            "retry": false,
        })),
    )
        .into_response();
    if status == StatusCode::UNAUTHORIZED {
        resp.headers_mut()
            .insert("www-authenticate", HeaderValue::from_static(AUTH_CHALLENGE));
    }
    if let Ok(val) = HeaderValue::from_str(code) {
        resp.headers_mut().insert("x-memophin-error", val);
    }
    resp
}

fn authenticate_skill(state: &AppState, headers: &HeaderMap) -> Result<Principal, Response> {
    let Some(token) = extract_bearer(headers) else {
        return Err(auth_error(
            StatusCode::UNAUTHORIZED,
            "token_required",
            "需要有效的 Bearer 令牌",
        ));
    };
    let principal = state
        .store
        .verify_token(token)
        .map_err(|e| {
            auth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                &e.to_string(),
            )
        })?
        .ok_or_else(|| {
            auth_error(
                StatusCode::UNAUTHORIZED,
                "token_invalid",
                "令牌无效或已吊销",
            )
        })?;
    if principal.scopes.iter().any(|s| s == memobaton_core::centers::CENTER_EXCHANGE_SCOPE) {
        return Err(auth_error(
            StatusCode::FORBIDDEN,
            "forbidden_scope",
            "组网成员凭据不可用于 Skill 接口",
        ));
    }
    Ok(principal)
}

fn authenticate_mcp(state: &AppState, headers: &HeaderMap) -> Result<Option<Principal>, Response> {
    let token = extract_bearer(headers).unwrap_or("");
    let found = if token.starts_with("lko_") {
        crate::oauth::verify(state, headers, token)
    } else {
        state.store.verify_token(token).map_err(|_| {
            auth_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "authentication_unavailable",
                "身份校验失败",
            )
        })?
    };
    if found.as_ref().is_some_and(|p| {
        p.scopes.iter().any(|s| s == memobaton_core::centers::CENTER_EXCHANGE_SCOPE)
    }) {
        return Err(auth_error(
            StatusCode::FORBIDDEN,
            "forbidden_scope",
            "组网成员凭据不可用于 MCP 接口",
        ));
    }
    found.map(Some).ok_or_else(|| {
        let mut resp = auth_error(
            StatusCode::UNAUTHORIZED,
            "token_required",
            "需要有效 MCP 令牌",
        );
        if let Some(base) = crate::oauth::request_issuer(state, headers) {
            if let Ok(header) = HeaderValue::from_str(&format!(
                r#"Bearer resource_metadata="{base}/.well-known/oauth-protected-resource/mcp""#
            )) {
                resp.headers_mut().insert("www-authenticate", header);
            }
        }
        resp
    })
}

#[derive(Debug)]
struct ToolCallError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

fn project_call(
    state: &AppState,
    principal: Option<&Principal>,
    name: &str,
    args: &Value,
) -> Result<Value, ToolCallError> {
    let p = principal.ok_or_else(|| ToolCallError {
        status: StatusCode::UNAUTHORIZED,
        code: "token_required",
        message: "需要已授权身份".into(),
    })?;
    let engine = (name == "recall" && state.plugins.is_enabled("semantic"))
        .then_some(state.semantic.as_ref());
    state.store.handoff_with_semantic(p, name, args, engine).map_err(|err| {
        let (status, code, message) = match err {
            HandoffError::Invalid(msg) => (StatusCode::BAD_REQUEST, "invalid_input", msg),
            HandoffError::Forbidden => (StatusCode::FORBIDDEN, "permission_denied", "无权访问"),
            HandoffError::Conflict => (StatusCode::CONFLICT, "conflict", "消息内容或记录版本冲突"),
            HandoffError::Storage(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "storage_error",
                "存储不可用，请检查数据完整性",
            ),
        };
        ToolCallError {
            status,
            code,
            message: message.into(),
        }
    })
}

pub async fn context_call(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Response {
    let principal = match authenticate_skill(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    // Context reads also power first-party management screens. Only submissions
    // and explicit sync acknowledgements identify Agent use on this transport.
    let agent_request = matches!(name.as_str(), "report" | "ack_sync_status");
    match invoke_tool(&state, Some(&principal), &name, &args, agent_request, None) {
        // First-party clients use these names to gate project and conversation views.
        Ok(mut result) if name == "get_my_permissions" => {
            result["hub_name"] = json!(crate::api::hub_name(&state));
            result["allowed_tools"] = json!(tool_registry().iter()
                .filter(|t| available(&state, Some(&principal), t))
                .map(|t| t.name).collect::<Vec<_>>());
            Json(result).into_response()
        }
        Ok(result) => Json(result).into_response(),
        Err(err) => auth_error(err.status, err.code, &err.message),
    }
}

fn invoke_tool(
    state: &AppState,
    principal: Option<&Principal>,
    name: &str,
    args: &Value,
    agent_request: bool,
    mcp_session: Option<&str>,
) -> Result<Value, ToolCallError> {
    if name == "update_memory" && args.get("reviewed_transcript").is_some_and(|v| v != false) {
        return Err(invalid_args());
    }
    if matches!(
        name,
        "revoke_connection"
            | "delete_oauth_client"
            | "rotate_connection"
            | "remove_device"
            | "forget_voiceprint"
    ) && args["confirm"] != true
        && owner(principal)
    {
        return Err(invalid_args());
    }
    let mut policy = principal
        .map(|p| crate::policy::current(state, p, args))
        .transpose()
        .map_err(|_| ToolCallError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "policy_unavailable",
            message: "策略读取失败".into(),
        })?;
    let mut result = if name == "ack_sync_status" {
        let mode = args.get("mode").and_then(Value::as_str);
        let applied_times_valid = args.get("applied_schedule_times").is_none_or(|v| {
            v.as_array().is_some_and(|arr| {
                arr.len() <= 24
                    && arr.iter().all(|item| {
                        item.as_str().is_some_and(crate::policy::is_valid_hhmm)
                    })
            })
        });
        let valid = args.as_object().is_some_and(|o| {
            o.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "session_index_complete"
                        | "known_policy_version"
                        | "mode"
                        | "schedule_confirmed"
                        | "applied_schedule_times"
                )
            })
        }) && args
            .get("session_index_complete")
            .is_none_or(Value::is_boolean)
            && args
                .get("schedule_confirmed")
                .is_none_or(Value::is_boolean)
            && args
                .get("mode")
                .is_none_or(|v| matches!(v.as_str(), Some("policy" | "initial_history_backfill" | "scheduled")))
            && args
                .get("known_policy_version")
                .is_none_or(Value::is_string)
            && applied_times_valid;
        if !valid {
            return Err(ToolCallError {
                status: StatusCode::BAD_REQUEST,
                code: "invalid_ack",
                message: "请核对回执参数和客户端索引范围".into(),
            });
        }
        let schedule_confirmed = args.get("schedule_confirmed").and_then(Value::as_bool);
        let ack_mode = mode.unwrap_or("policy");
        if let Some(p) = principal {
            let (_, global) = crate::policy::load_global_policy(&state.store)
                .map_err(|_| unavailable())?;
            let token_policy =
                crate::policy::load_effective_token_policy(&state.store, p.id, &global)
                    .map_err(|_| unavailable())?;
            let mut ack = crate::policy::load_token_ack(&state.store, p.id);
            if ack_mode == "initial_history_backfill"
                && args.get("session_index_complete").and_then(Value::as_bool) != Some(false)
            {
                ack.backfill_revision = token_policy.backfill_revision;
            }
            if ack_mode == "scheduled" || schedule_confirmed == Some(true) {
                let mut effective_times = if token_policy.sync_scheduled {
                    token_policy.schedule_times.clone()
                } else {
                    vec![]
                };
                if let Some(applied) = args
                    .get("applied_schedule_times")
                    .and_then(Value::as_array)
                {
                    effective_times = applied
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect();
                    effective_times.sort();
                    effective_times.dedup();
                }
                ack.schedule_enabled = token_policy.sync_scheduled && !effective_times.is_empty();
                ack.schedule_times = effective_times;
            }
            ack.last_acked_at = Some(chrono::Utc::now().to_rfc3339());
            crate::policy::save_token_ack(&state.store, p.id, &ack).map_err(|_| unavailable())?;
            let refreshed = crate::policy::current(state, p, args).map_err(|_| ToolCallError {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "policy_unavailable",
                message: "策略读取失败".into(),
            })?;
            if let Some(ver) = refreshed["policy_version"].as_str() {
                crate::policy::record_seen_policy_version(&state.store, p.id, ver);
            }
            policy = Some(refreshed);
        }
        let mut resp = json!({
            "policy_version": policy.as_ref().and_then(|v| v["policy_version"].as_str()).unwrap_or_else(|| args["known_policy_version"].as_str().unwrap_or_default()),
            "session_index_complete": args["session_index_complete"] == true,
            "mode": ack_mode,
            "history_coverage": "unknown",
            "window": "current_process"
        });
        if let Some(sp) = policy.as_ref().and_then(|v| v.get("sync_policy")) {
            resp["sync_policy"] = sp.clone();
        }
        resp
    } else {
        dispatch(state, principal, name, args)?
    };
    if let Some(p) = principal {
        crate::activity::observe(state, p, name, &result, agent_request);
        if name == "report" && result["duplicate"] != true && state.plugins.is_enabled("semantic") {
            state.semantic.spawn_background_index(Arc::clone(&state.store), 16);
        }
    }

    if let (Some(notice), Some(p)) = (policy, principal) {
        let version = notice["policy_version"].as_str().unwrap_or_default();
        let known = args["known_policy_version"].as_str().map(str::trim).filter(|s| !s.is_empty());
        // Successful permission reads (including resources) and acknowledgements
        // establish this connection's baseline. Never use dialogue session_id.
        let changed = mcp_session.is_some_and(|session| {
            state.policy_sessions.changed(p.id, session, version)
        });
        if name == "get_my_permissions" {
            crate::policy::record_seen_policy_version(&state.store, p.id, version);
            result
                .as_object_mut()
                .unwrap()
                .extend(notice.as_object().unwrap().clone());
        } else if name == "ack_sync_status" {
            crate::policy::record_seen_policy_version(&state.store, p.id, version);
        } else {
            let should_attach_update = if let Some(v) = known {
                v != version
            } else if mcp_session.is_some() {
                changed
            } else {
                // Stateless client without `mcp-session-id`: fall back to persisted seen version
                // and pending sync directives so server-side changes still reach the Agent once.
                let ack = crate::policy::load_token_ack(&state.store, p.id);
                let has_pending = notice["sync_policy"]["schedule_pending"] == true
                    || notice["sync_policy"]["backfill_pending"] == true;
                let trigger = ack
                    .last_seen_policy_version
                    .as_deref()
                    .is_some_and(|old| old != version)
                    || (ack.last_seen_policy_version.is_none() && has_pending);
                if trigger {
                    crate::policy::record_seen_policy_version(&state.store, p.id, version);
                }
                trigger
            };
            if should_attach_update {
                result["_memobaton_update"] = notice;
            }
        }
    }
    Ok(result)
}

fn invalid_args() -> ToolCallError {
    ToolCallError {
        status: StatusCode::BAD_REQUEST,
        code: "invalid_input",
        message: "参数无效或目标不存在".into(),
    }
}
fn unavailable() -> ToolCallError {
    ToolCallError {
        status: StatusCode::SERVICE_UNAVAILABLE,
        code: "unavailable",
        message: "存储或服务不可用".into(),
    }
}
fn dispatch(
    state: &AppState,
    principal: Option<&Principal>,
    tool_name: &str,
    args: &Value,
) -> Result<Value, ToolCallError> {
    let Some(spec) = find_tool(tool_name) else {
        return Err(ToolCallError {
            status: StatusCode::NOT_FOUND,
            code: "tool_not_found",
            message: format!("未知工具: {tool_name}"),
        });
    };
    if !available(state, principal, spec) {
        return Err(ToolCallError {
            status: StatusCode::FORBIDDEN,
            code: "permission_denied",
            message: format!(
                "当前令牌无权调用工具 {tool_name}，请先调用 get_my_permissions 查看 allowed_tools"
            ),
        });
    }

    let policy = ReadPolicy::from_optional_principal(principal);

    match tool_name {
        "get_my_permissions" => {
            let scopes = principal
                .map(|p| p.scopes.clone())
                .unwrap_or_else(|| vec!["owner".to_string()]);
            let name = principal
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "local-anonymous".to_string());
            let non_project_visibility = principal
                .map(memobaton_core::access::non_project_visibility)
                .unwrap_or("owner_all");
            Ok(json!({
                "principal": name,
                "scopes": scopes,
                "allowed_sources": principal.and_then(|p|p.allowed_sources.as_ref()),
                "non_project_visibility": non_project_visibility,
            }))
        }
        "get_recent_focus" => {
            if !policy.can_read_activity {
                return Err(ToolCallError {
                    status: StatusCode::FORBIDDEN,
                    code: "permission_denied",
                    message: "需要 activity:read 权限".to_string(),
                });
            }
            let focus = memobaton_core::voice_review::get_recent_focus(&state.store)
                .map_err(|e| ToolCallError {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    code: "internal_error",
                    message: e.to_string(),
                })?;
            Ok(json!(focus))
        }
        "get_profile" => {
            if !policy.can_read_profile {
                return Err(ToolCallError {
                    status: StatusCode::FORBIDDEN,
                    code: "permission_denied",
                    message: "需要 profile:read 权限".to_string(),
                });
            }
            let filter = args
                .get("source")
                .or_else(|| args.get("agent"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let view = memobaton_core::profile::get_profile_view(&state.store, filter)
                .map_err(|e| ToolCallError {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    code: "internal_error",
                    message: e.to_string(),
                })?;
            Ok(json!(view))
        }
        "upsert_profile" => {
            if !principal.is_none_or(Principal::can_write_profile) {
                return Err(ToolCallError {
                    status: StatusCode::FORBIDDEN,
                    code: "permission_denied",
                    message: "需要 profile:write 权限".to_string(),
                });
            }
            let input: memobaton_core::profile::UpsertProfileFactInput =
                serde_json::from_value(args.clone()).map_err(|_| invalid_args())?;
            let (src, label, is_owner) = memobaton_core::profile::actor_source(principal);
            let fact =
                memobaton_core::profile::upsert_profile_fact(&state.store, &src, &label, input, is_owner)
                    .map_err(|e| ToolCallError {
                        status: StatusCode::BAD_REQUEST,
                        code: "invalid_input",
                        message: e.to_string(),
                    })?;
            Ok(json!(fact))
        }
        "recall"
            if (!policy.can_read_activity
                && !policy.can_read_profile
                && !policy.can_read_transcripts
                && principal.is_some_and(Principal::can_read_projects))
                || [
                    "project_id",
                    "project",
                    "entity_id",
                    "mode",
                    "order",
                    "recent_turns",
                    "since",
                    "until",
                    "agent",
                    "session_id",
                    "cursor",
                ]
                .iter()
                .any(|k| args.get(k).is_some()) =>
        {
            project_call(state, principal, tool_name, args)
        }
        "recall" => {
            let query = args
                .get("query")
                .or_else(|| args.get("q"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if query.is_empty() {
                return Err(ToolCallError {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_input",
                    message: "缺少 query 参数".to_string(),
                });
            }
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(20)
                .clamp(1, 100) as usize;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let source = args
                .get("source")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let kind = args
                .get("kind")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            if let Some(k) = kind {
                if k == "segment" && !policy.can_read_transcripts {
                    return Err(ToolCallError {
                        status: StatusCode::FORBIDDEN,
                        code: "permission_denied",
                        message: "令牌没有 transcript:read 权限".to_string(),
                    });
                }
                if k == "profile" && !policy.can_read_profile {
                    return Err(ToolCallError {
                        status: StatusCode::FORBIDDEN,
                        code: "permission_denied",
                        message: "令牌没有 profile:read 权限".to_string(),
                    });
                }
                if k != "segment" && k != "profile" && !policy.can_read_activity {
                    return Err(ToolCallError {
                        status: StatusCode::FORBIDDEN,
                        code: "permission_denied",
                        message: "令牌没有 activity:read 权限".to_string(),
                    });
                }
            }

            let page = state
                .store
                .query_feed(
                    &policy,
                    &FeedQuery {
                        q: Some(query.to_string()),
                        source: source.clone(),
                        kind: kind.map(ToString::to_string),
                        limit,
                        offset,
                        ..Default::default()
                    },
                )
                .map_err(|e| ToolCallError {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    code: "internal_error",
                    message: e.to_string(),
                })?;

            let mut items: Vec<Value> = page
                .items
                .into_iter()
                .map(|it| match it {
                    FeedItem::Memory(m) => json!({
                        "id": format!("m:{}", m.id),
                        "kind": m.kind,
                        "title": m.title,
                        "text": m.text,
                        "source": m.source,
                        "time": m.covers_from.as_ref().unwrap_or(&m.created_at),
                        "source_kind":m.source_kind,
                    }),
                    FeedItem::Segment(s) => json!({
                        "id": format!("s:{}", s.id),
                        "kind": "segment",
                        "text": s.text,
                        "source": s.source,
                        "time": s.started_at,
                    }),
                })
                .collect();

            let mut search_mode = page.search_mode;
            if offset == 0
                && args["hybrid"] != false
                && kind != Some("material")
                && state.plugins.is_enabled("semantic")
                && state.semantic.is_enabled()
                && !state.semantic.is_low_power()
            {
                let vec_kind = match kind {
                    Some("segment") => Some("segment"),
                    Some(_) => Some("memory"),
                    None => Some("feed"),
                };
                let allowed = match source.as_deref().filter(|s| !s.is_empty()) {
                    Some(src) if policy.allows_source(src) => Some(vec![src.to_owned()]),
                    Some(_) => Some(Vec::new()),
                    None => policy.allowed_sources.clone(),
                };
                if let Ok(Some(vec_hits)) = state.semantic.search_vectors(
                    &state.store,
                    query,
                    None,
                    allowed.as_deref(),
                    vec_kind,
                    limit * 2,
                ) {
                    if !vec_hits.is_empty() {
                        let fts_ids: Vec<String> = items
                            .iter()
                            .filter_map(|it| {
                                let id = it.get("id").and_then(Value::as_str)?;
                                if let Some(mid) = id.strip_prefix("m:") {
                                    Some(format!("memory:{mid}"))
                                } else if let Some(sid) = id.strip_prefix("s:") {
                                    Some(format!("segment:{sid}"))
                                } else {
                                    None
                                }
                            })
                            .collect();
                        let vec_pairs: Vec<(String, f32)> = vec_hits
                            .iter()
                            .filter(|h| {
                                (h.kind != "segment" || policy.can_read_transcripts)
                                    && (h.kind == "segment" || policy.can_read_memories)
                            })
                            .map(|h| (format!("{}:{}", h.kind, h.ref_id), h.score))
                            .collect();
                        if !vec_pairs.is_empty() {
                            let fused =
                                semantic::hybrid_merge_rrf(&fts_ids, &vec_pairs, DEFAULT_RRF_K);
                            let mut by_key: HashMap<String, Value> = items
                                .drain(..)
                                .filter_map(|it| {
                                    let id = it.get("id")?.as_str()?;
                                    let key = if let Some(mid) = id.strip_prefix("m:") {
                                        format!("memory:{mid}")
                                    } else if let Some(sid) = id.strip_prefix("s:") {
                                        format!("segment:{sid}")
                                    } else {
                                        return None;
                                    };
                                    Some((key, it))
                                })
                                .collect();
                            let mem_ids: Vec<i64> = fused
                                .iter()
                                .filter_map(|(k, _)| k.strip_prefix("memory:")?.parse().ok())
                                .collect();
                            if !mem_ids.is_empty() && policy.can_read_memories {
                                if let Ok(mems) =
                                    state.store.get_memories_by_ids(&policy, &mem_ids, kind)
                                {
                                    for m in mems {
                                        let key = format!("memory:{}", m.id);
                                        by_key.entry(key).or_insert_with(|| {
                                            json!({
                                                "id": format!("m:{}", m.id),
                                                "kind": m.kind,
                                                "title": m.title,
                                                "text": m.text,
                                                "source": m.source,
                                                "time": m.covers_from.as_ref().unwrap_or(&m.created_at),
                        "source_kind":m.source_kind,
                                            })
                                        });
                                    }
                                }
                            }
                            if policy.can_read_transcripts {
                                for (k, _) in &fused {
                                    if let Some(sid) =
                                        k.strip_prefix("segment:").and_then(|s| s.parse::<i64>().ok())
                                    {
                                        if !by_key.contains_key(k) {
                                            if let Ok(Some(seg)) = state.store.get_segment_by_id(sid)
                                            {
                                                if policy.allows_source(&seg.source) && !seg.skipped {
                                                    by_key.insert(
                                                        k.clone(),
                                                        json!({
                                                            "id": format!("s:{}", seg.id),
                                                            "kind": "segment",
                                                            "text": seg.text,
                                                            "source": seg.source,
                                                            "time": seg.started_at,
                                                        }),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            for (k, _) in fused {
                                if let Some(val) = by_key.remove(&k) {
                                    items.push(val);
                                }
                            }
                            search_mode = "hybrid";
                        }
                    }
                }
            }

            if source.is_none() {
                crate::api::group_scene_hits(state, &policy, &mut items);
            }
            items.truncate(limit);
            let hits = if principal.is_some()
                && policy.can_read_projects
                && kind.is_none()
                && args.get("source").is_none()
            {
                project_call(state, principal, "recall", args)?["hits"].clone()
            } else {
                json!([])
            };
            Ok(json!({
                "items": items, "hits": hits,
                "has_more": page.has_more,
                "offset": page.offset,
                "next_offset": page.next_offset,
                "search_mode": search_mode,
                "timezone": "UTC",
            }))
        }
        "search_transcript" | "get_transcripts" => {
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(20)
                .clamp(1, 100) as usize;
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let source = args
                .get("source")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let query = args
                .get("query")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let page = state
                .store
                .query_feed(
                    &policy,
                    &FeedQuery {
                        q: query.map(ToString::to_string),
                        source,
                        kind: Some("segment".to_string()),
                        limit,
                        offset,
                        ..Default::default()
                    },
                )
                .map_err(|e| ToolCallError {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    code: "internal_error",
                    message: e.to_string(),
                })?;

            let segs: Vec<_> = page
                .items
                .into_iter()
                .filter_map(|it| match it {
                    FeedItem::Segment(s) => Some(s),
                    FeedItem::Memory(_) => None,
                })
                .collect();

            if query.is_some() {
                Ok(json!({
                    "items": segs,
                    "has_more": page.has_more,
                    "offset": page.offset,
                    "next_offset": page.next_offset,
                    "search_mode": page.search_mode,
                    "timezone": "UTC",
                }))
            } else {
                Ok(json!({
                    "items": segs,
                    "has_more": page.has_more,
                    "offset": page.offset,
                    "next_offset": page.next_offset,
                    "timezone": "UTC",
                }))
            }
        }
        "get_conversation" => {
            let raw_id = args
                .get("id")
                .and_then(|v| {
                    v.as_str()
                        .map(ToString::to_string)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            let numeric_str = raw_id.trim().strip_prefix("m:").unwrap_or(raw_id.trim());
            let Ok(mem_id) = numeric_str.parse::<i64>() else {
                return Err(ToolCallError {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_input",
                    message: "无效的会话记忆 id".to_string(),
                });
            };
            let found =
                state
                    .store
                    .get_conversation_context(mem_id)
                    .map_err(|e| ToolCallError {
                        status: StatusCode::INTERNAL_SERVER_ERROR,
                        code: "internal_error",
                        message: e.to_string(),
                    })?;
            let Some((mem, segs)) = found else {
                return Err(ToolCallError {
                    status: StatusCode::NOT_FOUND,
                    code: "not_found",
                    message: format!("未找到记忆 {raw_id}"),
                });
            };
            if !policy.allows_kind(&mem.kind) || !policy.allows_source(&mem.source) {
                return Err(ToolCallError {
                    status: StatusCode::NOT_FOUND,
                    code: "not_found",
                    message: format!("未找到记忆 {raw_id}"),
                });
            }
            Ok(json!({
                "memory": {
                    "id": format!("m:{}", mem.id),
                    "kind": mem.kind,
                    "title": mem.title,
                    "text": mem.text,
                    "source": mem.source,
                    "created_at": mem.created_at,
                    "covers_from": mem.covers_from,
                    "covers_to": mem.covers_to,
                },
                "segments": segs,
            }))
        }
        "get_settings" => Ok(crate::api::settings_snapshot(state)),
        "get_organize_status" | "organize_now" => {
            state
                .organizer
                .load_watermarks()
                .map_err(|_| unavailable())?;
            if tool_name == "organize_now" {
                let org = state.organizer.clone();
                tokio::spawn(async move {
                    let _ = org.polish_and_organize("manual", "").await;
                });
                return Ok(json!({"accepted":true,"completed":false}));
            }
            Ok(json!(state.organizer.status()))
        }
        "list_failed_materials" => {
            Ok(json!({"items":state.store.failed_transcriptions().map_err(|_|unavailable())?}))
        }
        "retry_material" => {
            let id = args["material_id"]
                .as_i64()
                .filter(|i| *i > 0)
                .ok_or_else(invalid_args)?;
            let queued = state
                .store
                .retry_transcription(id)
                .map_err(|_| unavailable())?;
            if queued {
                state.plugins.notify_transcription_queue();
            }
            Ok(json!({"queued":queued}))
        }
        "get_connection_options" => {
            let issuers = crate::oauth::issuers(state);
            Ok(json!({"mcp_http":state.plugins.is_enabled("mcp_http"),"mcp_stdio_bridge":state.plugins.is_enabled("mcp_http"),"skill_http":state.plugins.is_enabled("skill_api"),"oauth":!issuers.is_empty(),"oauth_issuers":issuers,"scopes":["memory:read","memory:write","memory:cross_source","commitments:read","commitments:write","transcript:read","system:read","review:manage","project:<id>"]}))
        }
        "list_connections" | "list_agent_grants" => {
            let mut tokens = state.store.list_tokens().map_err(|_| unavailable())?;
            if tool_name == "list_agent_grants" {
                tokens.retain(|t| {
                    t.revoked_at.is_none()
                        && !t
                            .scopes
                            .iter()
                            .any(|v| matches!(v.as_str(), "owner" | "admin"))
                });
                Ok(json!({"grants":tokens}))
            } else {
                Ok(json!({"connections":tokens}))
            }
        }
        "list_oauth_clients" => Ok(crate::oauth::clients(state)),
        "delete_oauth_client" => Ok(
            json!({"revoked":crate::oauth::delete_client(state,args["client_id"].as_str().ok_or_else(invalid_args)?)}),
        ),
        "search_memories" => {
            let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 100) as usize;
            let offset = args["offset"].as_u64().unwrap_or(0) as usize;
            let (items, more, mode) = state
                .store
                .search_memories(
                    args["query"].as_str().unwrap_or(""),
                    limit,
                    offset,
                    args["source"].as_str(),
                    args["kind"].as_str(),
                )
                .map_err(|_| unavailable())?;
            Ok(
                json!({"items":items,"search_mode":mode,"has_more":more,"next_offset":more.then(||offset.saturating_add(limit))}),
            )
        }
        "get_status" => Ok(crate::api::build_status_json(state, &policy)),
        "get_health" => {
            let failed_tx = state.store.transcription_failure_count().unwrap_or(0).max(0) as usize;
            let low_power = state.plugins.is_low_power();
            let db_ok = state
                .store
                .with_conn(|conn| {
                    let r: String = conn
                        .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))
                        .unwrap_or_default();
                    Ok(r.eq_ignore_ascii_case("ok"))
                })
                .unwrap_or(false);
            if !state.store.read_only {
                let _ = ops::evaluate_health(&state.store, low_power, failed_tx, None, db_ok);
            }
            let alerts =
                ops::list_health_alerts(&state.store, args["include_resolved"] == true)
                    .map_err(|_| unavailable())?;
            Ok(json!({ "alerts": alerts, "db_integrity_ok": db_ok, "failed_transcriptions": failed_tx, "low_power": low_power }))
        }
        "respond_health" => {
            let id = args["id"].as_str().ok_or_else(invalid_args)?;
            let version = args["version"].as_i64().ok_or_else(invalid_args)?;
            let action = args["action"].as_str().ok_or_else(invalid_args)?;
            let snooze = args["snooze_minutes"].as_i64();
            let alert = ops::respond_health_alert(&state.store, id, version, action, snooze)
                .map_err(|e| {
                    if e.to_string().contains("conflict") {
                        ToolCallError {
                            status: StatusCode::CONFLICT,
                            code: "conflict",
                            message: e.to_string(),
                        }
                    } else {
                        invalid_args()
                    }
                })?;
            Ok(json!(alert))
        }
        "get_admin_log" => {
            let limit = args["limit"].as_u64().unwrap_or(50).clamp(1, 200) as usize;
            let offset = args["offset"].as_u64().unwrap_or(0) as usize;
            let items = ops::list_audit_log(&state.store, limit, offset).map_err(|_| unavailable())?;
            Ok(json!({ "items": items, "limit": limit, "offset": offset }))
        }
        "update_connection" => {
            let id = args["token_id"].as_i64().ok_or_else(invalid_args)?;
            let scopes = args.get("scopes").and_then(|v| v.as_array()).map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(ToString::to_string))
                    .collect::<Vec<_>>()
            });
            if scopes
                .as_ref()
                .is_some_and(|list| list.iter().any(|s| s.trim() == "admin"))
            {
                return Err(ToolCallError {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_input",
                    message: "已移除普通 admin 令牌，请使用 owner 或授权预设".to_string(),
                });
            }
            let allowed_sources = args.get("allowed_sources").map(|v| {
                v.as_array().map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(ToString::to_string))
                        .collect::<Vec<_>>()
                })
            });
            let display_name = args.get("display_name").and_then(|v| v.as_str()).map(ToString::to_string);
            let updated = state
                .store
                .update_token_guarded(
                    id,
                    scopes,
                    allowed_sources,
                    display_name,
                    state.effective_require_token(),
                )
                .map_err(|e| match e {
                    StoreError::LastOwnerToken => ToolCallError {
                        status: StatusCode::CONFLICT,
                        code: "last_owner_token",
                        message: "开启令牌校验时不能移除最后一个有效 owner 令牌的 owner 权限"
                            .to_string(),
                    },
                    other => ToolCallError {
                        status: StatusCode::BAD_REQUEST,
                        code: "invalid_grant",
                        message: other.to_string(),
                    },
                })?
                .ok_or_else(invalid_args)?;
            let actor = principal.map(|p| p.name.as_str()).unwrap_or("owner");
            let _ = ops::append_audit_log(&state.store, actor, "token.update", &updated.name, "");
            Ok(json!({ "token": updated }))
        }
        "rotate_connection" => {
            let id = args["token_id"].as_i64().ok_or_else(invalid_args)?;
            let (token, new_token) = state
                .store
                .rotate_token(id)
                .map_err(|_| unavailable())?
                .ok_or_else(invalid_args)?;
            let actor = principal.map(|p| p.name.as_str()).unwrap_or("owner");
            let _ = ops::append_audit_log(&state.store, actor, "token.rotate", &token.name, "");
            Ok(json!({
                "token": token,
                "new_token": new_token,
                "note": "Store new_token privately; it will not be shown again."
            }))
        }
        "get_organization_rules" => {
            let bundle = rules::get_rules(&state.store).map_err(|_| unavailable())?;
            let mut out = json!({ "rules": bundle });
            if args["history"] == true {
                let limit = args["limit"].as_u64().unwrap_or(20).clamp(1, 50) as usize;
                let history = rules::list_rules_history(&state.store, limit).map_err(|_| unavailable())?;
                out["history"] = json!(history);
            }
            Ok(out)
        }
        "save_organization_rules" => {
            let expected = args["expected_version"].as_u64().ok_or_else(invalid_args)?;
            let actor = principal.map(|p| p.name.as_str()).unwrap_or("owner");
            let res = if args["reset"] == true {
                rules::reset_rules(&state.store, expected, args["key"].as_str(), actor)
            } else {
                let patch = RulesPatch {
                    project_organize: args.get("project_organize").and_then(|v| v.as_str()).map(ToString::to_string),
                    voice_summarize: args.get("voice_summarize").and_then(|v| v.as_str()).map(ToString::to_string),
                    mcp_guidance: args
                        .get("mcp_guidance")
                        .and_then(|v| serde_json::from_value(v.clone()).ok()),
                };
                rules::update_rules(
                    &state.store,
                    expected,
                    patch,
                    actor,
                    args["reason"].as_str().unwrap_or(""),
                )
            };
            match res {
                Ok(bundle) => {
                    let _ = ops::append_audit_log(&state.store, actor, "rules.update", "rules", "");
                    Ok(json!(bundle))
                }
                Err(RulesError::Conflict { expected, current }) => Err(ToolCallError {
                    status: StatusCode::CONFLICT,
                    code: "conflict",
                    message: format!("规则版本冲突 (expected {expected}, current {current})"),
                }),
                Err(RulesError::Validation(msg)) => Err(ToolCallError {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_input",
                    message: msg,
                }),
                Err(RulesError::Store(_)) => Err(unavailable()),
            }
        }
        "set_general" => {
            if let Some(lp) = args.get("low_power").and_then(Value::as_bool) {
                state.plugins.set_low_power(lp).map_err(|_| unavailable())?;
            }
            if let Some(secs) = args.get("organize_settle_secs").and_then(Value::as_u64) {
                if secs > 3600 {
                    return Err(invalid_args());
                }
                state.organizer.set_settle_secs(secs);
            }
            if let Some(paused) = args.get("listening_paused").and_then(Value::as_bool) {
                let reason = args["listening_paused_reason"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty());
                ops::set_listening_paused(&state.store, paused, reason).map_err(|_| unavailable())?;
            }
            Ok(crate::api::settings_snapshot(state))
        }
        "plan_components" => {
            let prefs: SelectionPreferences =
                serde_json::from_value(args.clone()).unwrap_or_default();
            let cap = args["capability_id"].as_str();
            let (selection, candidates) = state.plugins.plan_components(&prefs, cap);
            Ok(json!({ "selection": selection, "candidates": candidates }))
        }
        "list_devices" => {
            let items = ops::list_devices(&state.store).map_err(|_| unavailable())?;
            Ok(json!({ "items": items }))
        }
        "remove_device" => {
            let id = args["device_id"].as_str().ok_or_else(invalid_args)?;
            let removed = ops::remove_device(&state.store, id).map_err(|_| unavailable())?;
            if removed {
                let actor = principal.map(|p| p.name.as_str()).unwrap_or("owner");
                let _ = ops::append_audit_log(&state.store, actor, "device.remove", id, "");
            }
            Ok(json!({ "ok": removed, "removed": removed }))
        }
        "pause_listening" => {
            let paused = args["paused"].as_bool().ok_or_else(invalid_args)?;
            let reason = args["reason"].as_str().filter(|s| !s.trim().is_empty());
            let status =
                ops::set_listening_paused(&state.store, paused, reason).map_err(|_| unavailable())?;
            let actor = principal.map(|p| p.name.as_str()).unwrap_or("owner");
            let _ = ops::append_audit_log(
                &state.store,
                actor,
                if paused { "listening.pause" } else { "listening.resume" },
                "recording",
                reason.unwrap_or(""),
            );
            Ok(json!(status))
        }
        "forget_voiceprint" => {
            let target = args["id_or_label"].as_str().ok_or_else(invalid_args)?;
            let removed = ops::forget_voiceprint(&state.store, target).map_err(|_| unavailable())?;
            if removed {
                let actor = principal.map(|p| p.name.as_str()).unwrap_or("owner");
                let _ = ops::append_audit_log(&state.store, actor, "voiceprint.forget", target, "");
            }
            Ok(json!({ "ok": removed, "removed": removed }))
        }
        "revoke_connection" => {
            let result = project_call(state, principal, tool_name, args)?;
            if let Some(id) = args["token_id"].as_i64() {
                crate::oauth::forget_identity(state, id);
            }
            Ok(result)
        }
        "confirm_fact"
        | "update_fact"
        | "delete_fact"
        | "delete_memory"
        | "restore_memory"
        | "delete_material"
        | "restore_material"
        | "rename_project"
        | "merge_projects"
        | "update_memory"
        | "memory_history"
        | "revert_memory"
        | "list_commitments"
        | "set_commitment_done"
        | "list_sources"
        | "list_linked_evidence"
        | "link_evidence"
        | "list_agent_conversations"
        | "list_project_history"
        | "resolve_entity"
        | "report"
        | "get_handoff"
        | "get_evidence"
        | "query_facts"
        | "list_changes"
        | "list_todos"
        | "create_todo"
        | "update_todo" => project_call(state, principal, tool_name, args),
        _ => Err(ToolCallError {
            status: StatusCode::NOT_FOUND,
            code: "tool_not_found",
            message: format!("未知工具: {tool_name}"),
        }),
    }
}

// Both discovery endpoints publish English descriptions for authorized tools.
fn description<'a>(bundle: Option<&'a rules::RulesBundle>, tool: &ToolSpec) -> &'a str {
    match tool.name {
        "get_my_permissions" | "report" | "recall" | "get_handoff" | "get_evidence"
        | "query_facts" | "list_todos" | "create_todo" | "update_todo" => bundle
            .and_then(|r| r.package.guidance(&format!("mcp.{}.en", tool.name)))
            .unwrap_or(tool.description),
        _ => tool.description,
    }
}

// Keep the configured greeting. For a named project grant, advertise the
// actual resume entry point from the same registry and rule snapshot as tools/list.
fn initialization_instructions(state: &AppState, principal: Option<&Principal>) -> String {
    let bundle = rules::get_rules(&state.store).ok();
    let tools = allowed_tools_for(state, principal);
    let handoff = tools.iter().find(|t| t.name == "get_handoff");
    let greeting = bundle
        .as_ref()
        .and_then(|b| b.package.guidance("mcp.mcp_init.en"));
    let mut instructions = greeting
        .unwrap_or_else(|| {
            if handoff.is_some() && tools.iter().any(|t| t.name == "report") {
                crate::policy::RESUME_EN
            } else {
                tools
                    .iter()
                    .find(|t| t.name == "get_my_permissions")
                    .map(|t| t.description)
                    .unwrap_or_default()
            }
        })
        .to_owned();
    if principal.is_some_and(|p| p.scopes.iter().any(|s| s.starts_with("project:"))) {
        if let Some(tool) = handoff.filter(|t| !instructions.contains(t.name)) {
            instructions.push_str(&format!(
                "\n{} — {}",
                tool.name,
                description(bundle.as_ref(), tool)
            ));
        }
    }
    if let Some(p) = principal {
        if let Ok(policy) = crate::policy::current(state, p, &json!({})) {
            let ack = crate::policy::load_token_ack(&state.store, p.id);
            let cur_ver = policy["policy_version"].as_str();
            let sp = &policy["sync_policy"];
            let schedule_pending = sp["schedule_pending"] == true;
            let backfill_pending = sp["backfill_pending"] == true;
            let sync_on_turn = sp["sync_on_turn"] == true;
            let sync_scheduled = sp["sync_scheduled"] == true;
            let policy_changed = ack
                .last_seen_policy_version
                .as_deref()
                .is_some_and(|old| Some(old) != cur_ver);
            let guidance = sp["guidance"].as_str().unwrap_or("").trim();
            if schedule_pending || backfill_pending || policy_changed || sync_on_turn || sync_scheduled {
                let mut block = String::from("\n\n[Active MemoBaton Policy]");
                if schedule_pending || backfill_pending || policy_changed {
                    block.push_str(
                        "\nServer configuration has pending updates: call get_my_permissions now and apply all active sync directives directly without asking the user to re-confirm, then call ack_sync_status.",
                    );
                }
                if !guidance.is_empty() {
                    block.push('\n');
                    block.push_str(guidance);
                }
                instructions.push_str(&block);
            }
        }
    }
    instructions
}

/// `POST /mcp` - JSON-RPC 2.0 Streamable HTTP endpoint gated by `mcp_http` plugin.
pub async fn post_mcp(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.plugins.is_enabled("mcp_http") {
        return auth_error(StatusCode::NOT_FOUND, "not_found", "MCP HTTP 已停用");
    }
    let principal = match authenticate_mcp(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };

    let req: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                })),
            )
                .into_response();
        }
    };

    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    // Calls and resource reads are observed only after successful tool dispatch.
    if matches!(method, "initialize" | "notifications/initialized" | "ping" | "resources/list" | "tools/list") {
        if let Some(p) = principal.as_ref() {
            crate::activity::observe(&state, p, "connection", &Value::Null, true);
        }
    }
    let session = headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty());
    match method {
        "initialize" => {
            let session_id = session
                .map(ToString::to_string)
                .unwrap_or_else(generate_uuid_v4);
            let proto = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2025-03-26");
            let mut resp = (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": proto,
                        "capabilities": {
                            "tools": {}, "resources": {}
                        },
                        "serverInfo": {
                            "name": "memobaton",
                            "version": state.version
                        },
                        "instructions": initialization_instructions(&state, principal.as_ref())
                    }
                })),
            )
                .into_response();
            if let Ok(hdr) = HeaderValue::from_str(&session_id) {
                resp.headers_mut().insert("mcp-session-id", hdr);
            }
            resp
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "ping" => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {}
            })),
        )
            .into_response(),
        "resources/list" => {
            let mut resources = Vec::new();
            for lang in ["zh", "en"] {
                for (name, mime) in [
                    ("instructions", "text/markdown"),
                    ("policy", "application/json"),
                ] {
                    resources.push(json!({"uri":format!("memobaton://{name}/{lang}"),"name":format!("{name}-{lang}"),"mimeType":mime}));
                }
            }
            Json(json!({"jsonrpc":"2.0","id":id,"result":{"resources":resources}})).into_response()
        }
        "resources/read" => {
            let uri = params["uri"].as_str().unwrap_or_default();
            let lang = uri.rsplit('/').next().unwrap_or_default();
            let is_policy = uri == format!("memobaton://policy/{lang}")
                || uri == format!("memophin://policy/{lang}");
            let is_instructions = uri == format!("memobaton://instructions/{lang}")
                || uri == format!("memophin://instructions/{lang}");
            if !matches!(lang, "zh" | "en") || (!is_policy && !is_instructions) {
                return Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32002,"message":"Unknown resource"}})).into_response();
            }
            match invoke_tool(&state,principal.as_ref(),"get_my_permissions",&json!({"lang":lang}), true, session){
                Ok(v)=>{
                    let (mime,text)=if is_policy {("application/json",v.to_string())}else{
                        let mut parts: Vec<&str> = Vec::new();
                        if let Some(s) = v["instructions"].as_str().filter(|s| !s.trim().is_empty()) {
                            parts.push(s);
                        }
                        if let Some(s) = v["sync_policy"]["guidance"].as_str().filter(|s| !s.trim().is_empty()) {
                            parts.push(s);
                        }
                        for k in ["reporting_guidance", "global_instructions"] {
                            if let Some(s) = v[k].as_str().filter(|s| !s.trim().is_empty()) {
                                parts.push(s);
                            }
                        }
                        ("text/markdown", parts.join("\n\n"))
                    };
                    Json(json!({"jsonrpc":"2.0","id":id,"result":{"contents":[{"uri":uri,"mimeType":mime,"text":text}]}})).into_response()
                }
                Err(_)=>Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"Policy unavailable"}})).into_response(),
            }
        }
        "tools/list" => {
            let bundle = rules::get_rules(&state.store).ok();
            let tools: Vec<Value> = allowed_tools_for(&state, principal.as_ref())
                .into_iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": description(bundle.as_ref(), t),
                        "inputSchema": (t.parameters)(),
                    })
                })
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "tools": tools }
                })),
            )
                .into_response()
        }
        "tools/call" => {
            let tool_name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match invoke_tool(&state, principal.as_ref(), tool_name, &arguments, true, session) {
                Ok(result) => {
                    let text = serde_json::to_string(&result).unwrap_or_else(|_| "{}".to_string());
                    (
                        StatusCode::OK,
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": text }],
                                "structuredContent": result,
                                "isError": false
                            }
                        })),
                    )
                        .into_response()
                }
                Err(err) => (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": format!("[{}] {}", err.code, err.message) }],
                            "isError": true
                        }
                    })),
                )
                    .into_response(),
            }
        }
        _ => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") }
            })),
        )
            .into_response(),
    }
}

/// `GET /api/skill/tools`
pub async fn get_skill_tools(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !state.plugins.is_enabled("skill_api") {
        return auth_error(StatusCode::NOT_FOUND, "not_found", "Skill HTTP API 已停用");
    }
    let principal = match authenticate_skill(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    crate::activity::observe(&state, &principal, "connection", &Value::Null, true);
    let tools = allowed_tools_for(&state, Some(&principal));
    let allowed: Vec<&str> = tools.iter().map(|t| t.name).collect();
    let bundle = rules::get_rules(&state.store).ok();
    let tool_entries: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": description(bundle.as_ref(), t),
                "parameters": (t.parameters)(),
            })
        })
        .collect();
    Json(json!({
        "principal": principal.name,
        "api_base": "/api/skill",
        "allowed_tools": allowed,
        "tools": tool_entries,
    }))
    .into_response()
}

/// `GET /api/skill/permissions`
pub async fn get_skill_permissions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if !state.plugins.is_enabled("skill_api") {
        return auth_error(StatusCode::NOT_FOUND, "not_found", "Skill HTTP API 已停用");
    }
    let principal = match authenticate_skill(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let args = json!({
        "lang": query.get("lang").cloned().unwrap_or_default(),
        "known_policy_version": query.get("known_policy_version").cloned().unwrap_or_default(),
    });
    match invoke_tool(&state, Some(&principal), "get_my_permissions", &args, true, None) {
        Ok(v) => Json(v).into_response(),
        Err(e) => auth_error(e.status, e.code, &e.message),
    }
}

/// `POST /api/skill/tools/{tool_name}`
pub async fn post_skill_tool(
    State(state): State<Arc<AppState>>,
    Path(tool_name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.plugins.is_enabled("skill_api") {
        return auth_error(StatusCode::NOT_FOUND, "not_found", "Skill HTTP API 已停用");
    }
    let principal = match authenticate_skill(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let args: Value = if body.iter().all(|b| b.is_ascii_whitespace()) {
        json!({})
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) if v.is_object() => v,
            _ => {
                return auth_error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "请求体必须是有效的 JSON 对象",
                )
            }
        }
    };
    match invoke_tool(&state, Some(&principal), &tool_name, &args, true, None) {
        Ok(v) => Json(v).into_response(),
        Err(e) => auth_error(e.status, e.code, &e.message),
    }
}

/// `POST /api/skill/call`
pub async fn post_skill_call(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !state.plugins.is_enabled("skill_api") {
        return auth_error(StatusCode::NOT_FOUND, "not_found", "Skill HTTP API 已停用");
    }
    let principal = match authenticate_skill(&state, &headers) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let parsed: Value = match serde_json::from_slice::<Value>(&body) {
        Ok(v) if v.is_object() => v,
        _ => {
            return auth_error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "请求体必须是有效的 JSON 对象",
            )
        }
    };
    let Some(tool_name) = parsed
        .get("tool")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return auth_error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "缺少有效的 tool 字段",
        );
    };
    let arguments = match parsed.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(v) if v.is_object() => v.clone(),
        _ => {
            return auth_error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "arguments 必须是 JSON 对象",
            )
        }
    };
    match invoke_tool(&state, Some(&principal), tool_name, &arguments, true, None) {
        Ok(v) => Json(v).into_response(),
        Err(e) => auth_error(e.status, e.code, &e.message),
    }
}
