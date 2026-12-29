//! Work transfer notices. The work authority transaction records one notice in
//! its reply, and the communication writer delivers it in the same transaction.

use super::ProtectedNotice;
use serde::{Deserialize, Serialize};

/// The reply key that carries a recorded transfer notice to the writer.
pub const TRANSFER_NOTICE_KEY: &str = "transfer_notice";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferKind {
    Takeover,
    HandoffOffer,
    HandoffAccept,
}

impl TransferKind {
    /// The reply key that lists the written notice and its deliveries.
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

    /// The delivery role of an explicit recipient: an earlier holder, or the
    /// session that receives a handoff offer.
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
    pub author: String,
    pub author_session_id: String,
    pub author_generation: i64,
    pub recipients: Vec<TransferRecipient>,
}
