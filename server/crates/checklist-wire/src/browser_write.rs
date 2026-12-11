//! Closed vocabulary shared by the browser gateway and both frontend targets.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const CHALLENGE_PATH: &str = "/v1/auth/browser/owner/challenge";
pub const PROOF_PURPOSE: &str = "browser_session_owner";
pub const COMMAND_PREFIX: &str = "/v1/commands/";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Ord, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserAction {
    HumanRequestAnswer,
    HumanRequestCancel,
    HumanRequestSnooze,
    MessageSend,
}

impl BrowserAction {
    pub const ALL: [Self; 4] = [
        Self::HumanRequestAnswer,
        Self::HumanRequestCancel,
        Self::HumanRequestSnooze,
        Self::MessageSend,
    ];

    pub fn method(self) -> &'static str {
        match self {
            Self::HumanRequestAnswer => "human_request_answer",
            Self::HumanRequestCancel => "human_request_cancel",
            Self::HumanRequestSnooze => "human_request_snooze",
            Self::MessageSend => "message_send",
        }
    }

    pub fn path(path: &str) -> Option<Self> {
        let name = path.strip_prefix(COMMAND_PREFIX)?;
        Self::ALL.into_iter().find(|action| action.method() == name)
    }

    pub fn body_limit(self) -> usize {
        match self {
            Self::MessageSend => 2 * 1024 * 1024,
            _ => 256 * 1024,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WriteInput {
    pub project_id: String,
    pub args: Value,
    #[serde(
        default,
        deserialize_with = "optional_command_id",
        skip_serializing_if = "Option::is_none"
    )]
    pub command_id: Option<String>,
}

pub fn optional_command_id<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofKind {
    OwnerDevice,
    BrowserAutheliaSession,
}

impl ProofKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OwnerDevice => "owner_device",
            Self::BrowserAutheliaSession => "browser_authelia_session",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommandReceipt {
    pub command_id: String,
    status: ReceiptStatus,
    proof_kind: ProofKind,
    result: CommandResult,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReceiptStatus {
    Succeeded,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum CommandResult {
    Request(RequestResult),
    Message(MessageResult),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RequestResult {
    project_id: String,
    request_id: String,
    state: RequestState,
    revision: String,
    owner_snoozed: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RequestState {
    Pending,
    Answered,
    Canceled,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct MessageResult {
    project_id: String,
    message_id: String,
    delivery_status: DeliveryStatus,
    deliveries: Vec<Delivery>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum DeliveryStatus {
    Queued,
    SavedForPickup,
    HistoryOnly,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    id: String,
    recipient_session_id: String,
    state: DeliveryState,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum DeliveryState {
    Queued,
}

impl CommandReceipt {
    pub fn matches(&self, project: &str, action: BrowserAction) -> bool {
        use crate::browser_selector::identifier_valid;
        if self.proof_kind != ProofKind::BrowserAutheliaSession
            || !canonical_command_id(&self.command_id)
            || !identifier_valid(project)
        {
            return false;
        }
        match &self.result {
            CommandResult::Request(row) => row.matches(project, action),
            CommandResult::Message(row) => {
                action == BrowserAction::MessageSend && row.matches(project)
            }
        }
    }
}

impl MessageResult {
    fn matches(&self, project: &str) -> bool {
        self.project_id == project
            && canonical_command_id(&self.message_id)
            && self.deliveries.len() <= 512
            && matches!(self.delivery_status, DeliveryStatus::Queued) != self.deliveries.is_empty()
            && self.deliveries.iter().all(Delivery::valid)
    }
}

impl Delivery {
    fn valid(&self) -> bool {
        canonical_command_id(&self.id)
            && crate::browser_selector::identifier_valid(&self.recipient_session_id)
    }
}

impl RequestResult {
    fn matches(&self, project: &str, action: BrowserAction) -> bool {
        self.project_id == project
            && crate::browser_selector::identifier_valid(&self.request_id)
            && self
                .revision
                .parse::<i64>()
                .is_ok_and(|rev| rev > 0 && rev.to_string() == self.revision)
            && matches!(
                (action, &self.state),
                (
                    BrowserAction::HumanRequestAnswer,
                    RequestState::Answered | RequestState::Pending
                ) | (BrowserAction::HumanRequestSnooze, RequestState::Pending)
                    | (BrowserAction::HumanRequestCancel, RequestState::Canceled)
            )
    }
}

pub fn canonical_command_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(uuid_byte_valid)
        && bytes.iter().any(|byte| !matches!(byte, b'-' | b'0'))
}

fn uuid_byte_valid((index, byte): (usize, &u8)) -> bool {
    if matches!(index, 8 | 13 | 18 | 23) {
        *byte == b'-'
    } else {
        byte.is_ascii_digit() || (b'a'..=b'f').contains(byte)
    }
}
