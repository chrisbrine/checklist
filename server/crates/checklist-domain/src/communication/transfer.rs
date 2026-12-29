//! Work transfer notices delivered by the communication writer in the same transaction.
use super::ProtectedNotice;
use serde::{Deserialize, Serialize};
pub const TRANSFER_NOTICE_KEY: &str = "transfer_notice";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferKind {
    Takeover,
    HandoffOffer,
    HandoffAccept,
}
impl TransferKind {
    pub fn reply_key(self) -> &'static str {
        match self {
            Self::Takeover => "takeover_notices",
            Self::HandoffOffer => "handoff_offer_notices",
            Self::HandoffAccept => "handoff_notices",
        }
    }
    pub fn notice(self) -> ProtectedNotice {
        match self {
            Self::Takeover => ProtectedNotice::Takeover,
            Self::HandoffOffer | Self::HandoffAccept => ProtectedNotice::Handoff,
        }
    }
    pub fn recipient_role(self) -> &'static str {
        match self {
            Self::Takeover | Self::HandoffAccept => "holder",
            Self::HandoffOffer => "recipient",
        }
    }
}
#[derive(Debug, Deserialize, Serialize)]
pub struct TransferRecipient {
    pub session_id: String,
    pub generation: i64,
    pub attempt_id: Option<String>,
}
#[derive(Debug, Deserialize, Serialize)]
pub struct TransferNotice {
    pub kind: TransferKind,
    pub project_id: String,
    pub task_id: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observer_body: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub same_holder_recovery: bool,
    pub author: String,
    pub author_session_id: String,
    pub author_generation: i64,
    pub recipients: Vec<TransferRecipient>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_transfer_notice_json_defaults_optional_fields() {
        let raw = serde_json::json!({
            "kind": "handoff_accept", "project_id": "p", "task_id": "t",
            "body": "Handoff accepted.", "author": "a", "author_session_id": "s",
            "author_generation": 1, "recipients": []
        });
        let parsed: TransferNotice = serde_json::from_value(raw).unwrap();
        assert!(parsed.observer_body.is_none() && !parsed.same_holder_recovery);
    }
}
