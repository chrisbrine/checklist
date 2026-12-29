//! Closed routing inputs and receipt rules shared by communication adapters.

pub mod container_relay;
pub mod designation;
pub mod mentions;
pub mod rich_content;
mod transfer;

pub use checklist_wire::{
    answer_content, delivery_timeline, designation_form, expected_response, inbox_generation_guard,
    inbox_projection, inbox_query, message_semantics, request_inspection, rich_content_css,
    semantics_validation,
};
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
