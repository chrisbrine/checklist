//! Closed routing inputs and receipt rules shared by communication adapters.

pub mod container_relay;
pub mod mentions;
pub mod rich_content;
mod transfer;

pub use transfer::{TRANSFER_NOTICE_KEY, TransferKind, TransferNotice, TransferRecipient};

use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    #[default]
    All,
    Holder,
    Orchestrator,
}

impl Audience {
    pub fn wire(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Holder => "holder",
            Self::Orchestrator => "orchestrator",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Recipient {
    Session { session_id: String },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProtectedNotice {
    HumanAnswer,
    Verdict,
    Takeover,
    Handoff,
    WorkHealth,
}

impl ProtectedNotice {
    pub fn wire(self) -> &'static str {
        match self {
            Self::HumanAnswer => "human_request_answer",
            Self::Verdict => "verdict",
            Self::Takeover => "takeover",
            Self::Handoff => "handoff",
            Self::WorkHealth => "work_health",
        }
    }
}

pub fn explicitly_received(state: &str, acknowledged_at_exists: bool) -> bool {
    acknowledged_at_exists && matches!(state, "acknowledged" | "addressed")
}

pub fn preview(body: &str, max_bytes: usize) -> (&str, bool) {
    let end = body.floor_char_boundary(max_bytes.min(body.len()));
    (&body[..end], end < body.len())
}

/// The owner answer must contain an explicit grant with no extra clauses.
pub fn grants_all_projects(value: &str) -> bool {
    let normalized = value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let normalized = normalized.trim_end_matches(['.', '!']);
    let normalized = normalized
        .strip_prefix("yes, ")
        .or_else(|| normalized.strip_prefix("yes "))
        .unwrap_or(normalized);
    for grantee in [
        "the checklist orchestrator",
        "checklist orchestrator",
        "the orchestrator",
        "orchestrator",
        "you",
        "this session",
    ] {
        for action in [
            "can use",
            "may use",
            "should have",
            "may have",
            "can have",
            "has",
            "gets",
            "grant",
            "give",
            "allow",
        ] {
            let prefix = if matches!(action, "grant" | "give" | "allow") {
                format!("{action} {grantee} ")
            } else {
                format!("{grantee} {action} ")
            };
            let Some(tail) = normalized.strip_prefix(&prefix) else {
                continue;
            };
            let scope = if matches!(action, "can use" | "may use") {
                Some(tail)
            } else {
                let tail = tail.strip_prefix("full ").unwrap_or(tail);
                tail.strip_prefix("access to ")
                    .or_else(|| tail.strip_prefix("access across "))
            };
            if let Some(scope) = scope
                && matches!(
                    scope.strip_prefix("everything in ").unwrap_or(scope),
                    "all projects" | "every project"
                )
            {
                return true;
            }
        }
    }
    false
}
