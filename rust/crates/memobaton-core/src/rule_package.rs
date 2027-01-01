//! Data-only organizer defaults. User edits and MCP guidance are separate.
use crate::rules::{RulesError, MAX_RULE_BYTES};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::LazyLock;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulePackage {
    pub schema: u32,
    pub edition: u32,
    pub project_organize: String,
    pub voice_summarize: String,
    pub profile: String,
    pub recent_focus: String,
    pub commitments: String,
    pub local_project: String,
    pub local_voice: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub guidance: BTreeMap<String, String>,
}

pub static BUILTIN: LazyLock<RulePackage> = LazyLock::new(|| {
    let package: RulePackage = serde_json::from_str(include_str!("memory_rules.json")).unwrap();
    package.validate().expect("invalid bundled rules");
    package
});

impl RulePackage {
    /// Consumers select a known template by name and keep their local fallback.
    pub fn guidance(&self, key: &str) -> Option<&str> {
        self.guidance.get(key).map(String::as_str)
    }

    pub fn validate(&self) -> Result<(), RulesError> {
        if self.schema != 1 || self.edition == 0 {
            return Err(RulesError::Validation("不兼容的整理规则版本".into()));
        }
        if self.guidance.len() > 128
            || self.guidance.keys().any(|key| {
                let mut parts = key.split('.');
                !matches!(parts.next(), Some("mcp" | "skill" | "agent" | "organize"))
                    || !parts.next().is_some_and(|name| {
                        (1..=96).contains(&name.len())
                            && name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    })
                    || !matches!(parts.next(), Some("zh" | "en"))
                    || parts.next().is_some()
            })
        {
            return Err(RulesError::Validation("指导文本键名或数量不兼容".into()));
        }
        for text in [
            &self.project_organize,
            &self.voice_summarize,
            &self.profile,
            &self.recent_focus,
            &self.commitments,
            &self.local_project,
            &self.local_voice,
        ]
        .into_iter()
        .chain(self.guidance.values())
        {
            if text.is_empty()
                || text.trim() != text
                || text.len() > MAX_RULE_BYTES
                || text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
            {
                return Err(RulesError::Validation("规则为空、过长或含非法字符".into()));
            }
        }
        Ok(())
    }
}
