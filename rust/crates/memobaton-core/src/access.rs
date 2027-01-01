//! Unified 4-category read policy shared by HTTP, MCP, Skill, and Ask surfaces.
//!
//! Categories (strictly isolated horizontally; NO per-project grant restrictions):
//! 1. **Project** (`project:read` / `project:write`): all projects + non-project Agent conversations.
//! 2. **Commitments** (`commitments:read` / `commitments:write`): all todos & commitments.
//! 3. **Activity** (`activity:read` / `activity:write` + sub-switch `transcript:read`):
//!    unified personal voice timeline memories (`summary`/`conversation`/`observation`/`activity`)
//!    and recent focus. Raw audio is NEVER exposed to Agents.
//! 4. **Profile** (`profile:read` / `profile:write`): per-source `user_profile_facts`,
//!    synthesized `memories(kind='profile')`, and confirmed people/glossary background.

use crate::store::Principal;
use serde::{Deserialize, Serialize};

/// SQL-ready source constraint resolved from an optional query `source` parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceFilter {
    All,
    Exact(String),
    InList(Vec<String>),
    DeniedEmpty,
}

impl SourceFilter {
    pub fn allows_source(&self, source: &str) -> bool {
        match self {
            SourceFilter::All => true,
            SourceFilter::Exact(name) => name == source,
            SourceFilter::InList(list) => list.iter().any(|name| name == source),
            SourceFilter::DeniedEmpty => false,
        }
    }
}

/// Normalize an optional list of source names (used by legacy API fields).
pub fn normalize_allowed_sources(sources: Option<Vec<String>>) -> Option<Vec<String>> {
    sources.map(|list| {
        let mut out = Vec::with_capacity(list.len());
        for raw in list {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !out.iter().any(|s: &String| s == trimmed) {
                out.push(trimmed.to_string());
            }
        }
        out
    })
}

/// Effective non-project dialogue visibility for a principal (kept for API/policy readability).
pub fn non_project_visibility(p: &Principal) -> &'static str {
    if p.is_owner() {
        "owner_all"
    } else if p.can_read_activity() || p.can_read_projects() {
        "category_all"
    } else {
        "none"
    }
}

/// Effective read permissions for a single request across all surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadPolicy {
    pub can_read_projects: bool,
    pub can_read_activity: bool,
    pub can_read_profile: bool,
    /// True when caller can read any non-project voice timeline memory (`activity` OR `profile`).
    pub can_read_memories: bool,
    pub can_read_transcripts: bool,
    pub can_read_commitments: bool,
    pub can_read_system: bool,
    pub can_read_admin: bool,
    pub allowed_sources: Option<Vec<String>>,
}

impl ReadPolicy {
    /// Full local read policy used only when `require_token == false` and no token header is supplied.
    pub fn anonymous_local() -> Self {
        Self {
            can_read_projects: true,
            can_read_activity: true,
            can_read_profile: true,
            can_read_memories: true,
            can_read_transcripts: true,
            can_read_commitments: true,
            can_read_system: true,
            can_read_admin: true,
            allowed_sources: None,
        }
    }

    pub fn from_principal(p: &Principal) -> Self {
        let can_read_projects = p.can_read_projects();
        let can_read_activity = p.can_read_activity();
        let can_read_profile = p.can_read_profile();
        let can_read_transcripts = p.can_read_transcripts();
        // Voice feed / `memories` table holds Activity (non-profile) and Profile (`kind='profile'`).
        // Pure `project:read` callers MUST NOT read personal voice memories!
        let can_read_memories = can_read_activity || can_read_profile;
        Self {
            can_read_projects,
            can_read_activity,
            can_read_profile,
            can_read_memories,
            can_read_transcripts,
            can_read_commitments: p.can_read_commitments(),
            can_read_system: p.can_read_system(),
            can_read_admin: p.can_admin(),
            allowed_sources: if p.is_owner() {
                None
            } else {
                normalize_allowed_sources(p.allowed_sources.clone())
            },
        }
    }

    pub fn from_optional_principal(p: Option<&Principal>) -> Self {
        match p {
            Some(principal) => Self::from_principal(principal),
            None => Self::anonymous_local(),
        }
    }

    pub fn allows_kind(&self, kind: &str) -> bool {
        if kind == "profile" {
            self.can_read_profile
        } else if is_memory_kind(kind) {
            self.can_read_activity
        } else {
            self.can_read_transcripts
        }
    }

    pub fn allows_source(&self, source: &str) -> bool {
        match &self.allowed_sources {
            None => true,
            Some(list) => list.iter().any(|s| s == source),
        }
    }

    pub fn resolve_source_filter(&self, requested_source: Option<&str>) -> SourceFilter {
        let req = requested_source.map(str::trim).filter(|s| !s.is_empty());
        match (&self.allowed_sources, req) {
            (None, None) => SourceFilter::All,
            (None, Some(name)) => SourceFilter::Exact(name.to_string()),
            (Some(allowed), _) if allowed.is_empty() => SourceFilter::DeniedEmpty,
            (Some(allowed), None) => SourceFilter::InList(allowed.clone()),
            (Some(allowed), Some(name)) => {
                if allowed.iter().any(|a| a == name) {
                    SourceFilter::Exact(name.to_string())
                } else {
                    SourceFilter::DeniedEmpty
                }
            }
        }
    }
}

pub fn is_memory_kind(kind: &str) -> bool {
    matches!(
        kind,
        "summary" | "conversation" | "observation" | "profile" | "activity"
    )
}
