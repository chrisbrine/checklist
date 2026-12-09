//! Exact enrolled desktop targets and native observation wire records.
use checklist_domain::communication::container_relay::Outcome;
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopProvider {
    Codex,
    Claude,
    Gemini,
}

impl DesktopProvider {
    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
        }
    }

    pub fn desktop_scope(self) -> Option<&'static str> {
        match self {
            Self::Codex => Some("codex_desktop"),
            Self::Claude => Some("claude_desktop"),
            Self::Gemini => None,
        }
    }
}

/// The exact existing enrollment, never an address chosen by message text.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub project_id: String,
    pub session_id: String,
    pub recipient_generation: i64,
    pub installation: String,
    pub conversation: Uuid,
    pub provider: DesktopProvider,
}

impl Target {
    pub fn check(&self) -> Result<(), Error> {
        if [&self.project_id, &self.session_id, &self.installation]
            .into_iter()
            .any(|s| s.is_empty() || s.len() > 512 || s.contains('\0'))
            || self.conversation.is_nil()
            || self.recipient_generation < 1
        {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum LeaseAction {
    Claim,
    ClaimHint { message_id: Uuid },
    Activate,
    Admit { delivery_id: Uuid, lease: Uuid },
    Release { delivery_id: Uuid, lease: Uuid },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RelayResult {
    ProviderAccepted {
        item_id: Option<String>,
    },
    TransportWritten,
    Refused,
    Uncertain {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<ObservationFailureReceipt>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case", deny_unknown_fields)]
pub enum ObservationFailureReceipt {
    HostStatusRecordFailed {
        failed_write: FailedObservationWrite,
        attempts: u8,
        route_generation: String,
        host_status: ClaudeStatus,
    },
    NativeReplyRecordFailed {
        failed_write: FailedObservationWrite,
        attempts: u8,
        route_generation: String,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailedObservationWrite {
    DeliveryHostStatus,
    NativeReplyRecord,
}

impl ObservationFailureReceipt {
    pub fn observation(&self, target: &Target) -> Result<&'static str, Error> {
        if target.provider != DesktopProvider::Claude {
            return Err(Error::InvalidInput);
        }
        let (observation, generation) = match self {
            Self::HostStatusRecordFailed {
                failed_write: FailedObservationWrite::DeliveryHostStatus,
                attempts: 3,
                route_generation,
                ..
            } => ("delivery_host_status", route_generation),
            Self::NativeReplyRecordFailed {
                failed_write: FailedObservationWrite::NativeReplyRecord,
                attempts: 3,
                route_generation,
            } => ("native_reply_record", route_generation),
            _ => return Err(Error::InvalidInput),
        };
        if generation != &target.recipient_generation.to_string() {
            return Err(Error::LeaseLost);
        }
        Ok(observation)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryResult {
    pub lease: Uuid,
    pub intent: Uuid,
    pub result: RelayResult,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum HostDeliveryResult {
    Desktop {
        target: Target,
        effect: DeliveryResult,
    },
    Container {
        recipient_session_id: Uuid,
        recipient_generation: i64,
        container_result: Outcome,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Followup {
    Pending,
    Removed,
    RemovedWithExec,
    Unreadable,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Observation {
    ClaudeStatus {
        delivery_id: Uuid,
        intent: Uuid,
        original_message_id: Uuid,
        status: ClaudeStatus,
    },
    ClaudeReply {
        delivery_id: Uuid,
        intent: Uuid,
        original_message_id: Uuid,
        body: String,
    },
    CodexQueue {
        delivery_id: Uuid,
        intent: Uuid,
        item_id: String,
        queue: Followup,
    },
    CodexReserveOpen {
        delivery_id: Uuid,
        intent: Uuid,
        item_id: String,
    },
    CodexOpenResult {
        delivery_id: Uuid,
        intent: Uuid,
        item_id: String,
        outcome: OpenOutcome,
    },
    Closure {
        process: ProcessProof,
        registry: RegistryProof,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenOutcome {
    ExitedZero,
    Failed,
    Refused,
    OutcomeUnknown,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeStatus {
    Held,
    Refused,
    Expired,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProcessProof {
    Gone { digest: Digest },
    Replaced { digest: Digest },
    Present,
    Shared,
    Unavailable,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum RegistryProof {
    Absent { digest: Digest },
    Replaced { digest: Digest },
    Present,
    Unavailable,
}
