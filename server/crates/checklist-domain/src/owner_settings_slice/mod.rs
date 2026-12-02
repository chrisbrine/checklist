//! The owner-controlled part of project settings.

use serde::{Deserialize, Serialize};

pub const GET: &str = "project_settings_get";
pub const SAVE: &str = "project_settings_save";
pub const REVISION_CONFLICT: &str = "REVISION_CONFLICT";
pub const FUTURE_ATTEMPTS: &str = "future_attempts";

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRuleChanges {
    Allowed,
    OwnerOnly,
}

impl AgentRuleChanges {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::OwnerOnly => "owner_only",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "allowed" => Some(Self::Allowed),
            "owner_only" => Some(Self::OwnerOnly),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub agent_rule_changes: AgentRuleChanges,
}

#[derive(Serialize)]
pub struct Settings {
    pub id: String,
    pub revision: i64,
    pub settings_revision: i64,
    pub policy_revision: i64,
    pub policy: Policy,
}

impl Settings {
    pub fn matches_revision(&self, expected: i64) -> bool {
        self.revision == expected
    }
}
