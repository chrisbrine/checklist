//! Owner command vocabulary shared by the browser gateway and both frontend targets.
//!
//! CL-1034 removes the 4-command Web write cap: authenticated owner browser sessions
//! may invoke any owner command exposed by the server registry while keeping disabled
//! assistant/host-broker commands and non-owner endpoints fenced.

mod intent;
mod routes;
pub use intent::*;
pub use routes::*;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Private server proof/session fields that must never appear in a browser receipt.
const FORBIDDEN_RECEIPT_FIELDS: &[&str] =
    &["claim_token", "owner_proof", "signature", "signed_envelope"];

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

    pub fn from_method(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.method() == name)
    }

    pub fn path(path: &str) -> Option<Self> {
        let name = path.strip_prefix(COMMAND_PREFIX)?;
        Self::from_method(name)
    }

    pub fn body_limit(self) -> usize {
        command_body_limit(self.method())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WriteInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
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
    Queued,
    Running,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum CommandResult {
    Request(RequestResult),
    Message(MessageResult),
    Owner(Value),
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
    pub fn result_mut(&mut self) -> Option<&mut Value> {
        match &mut self.result {
            CommandResult::Owner(value) => Some(value),
            CommandResult::Request(_) | CommandResult::Message(_) => None,
        }
    }

    pub fn matches(&self, project: &str, action: BrowserAction) -> bool {
        self.matches_method(Some(project), action.method())
    }

    pub fn matches_method(&self, project: Option<&str>, method: &str) -> bool {
        self.matches_method_with_proof(project, method, ProofKind::BrowserAutheliaSession)
    }

    pub fn matches_method_with_proof(
        &self,
        project: Option<&str>,
        method: &str,
        proof: ProofKind,
    ) -> bool {
        use crate::browser_selector::identifier_valid;
        if self.proof_kind != proof
            || !canonical_command_id(&self.command_id)
            || !is_owner_challenge_method(method)
            || project.is_some_and(|id| !identifier_valid(id))
        {
            return false;
        }
        if let Some(action) = BrowserAction::from_method(method) {
            return self.matches_legacy_action(project, action);
        }
        match &self.result {
            CommandResult::Owner(value) => owner_result_valid(value, project),
            CommandResult::Request(row) => project.is_none_or(|id| row.project_id == id),
            CommandResult::Message(row) => project.is_none_or(|id| row.project_id == id),
        }
    }

    fn matches_legacy_action(&self, project: Option<&str>, action: BrowserAction) -> bool {
        let Some(project) = project else {
            return false;
        };
        if !matches!(self.status, ReceiptStatus::Succeeded) {
            return false;
        }
        match &self.result {
            CommandResult::Request(row) => row.matches(project, action),
            CommandResult::Message(row) => {
                action == BrowserAction::MessageSend && row.matches(project)
            }
            CommandResult::Owner(_) => false,
        }
    }
}

fn owner_result_valid(value: &Value, project: Option<&str>) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if let (Some(expected), Some(actual)) = (project, obj.get("project_id").and_then(Value::as_str))
        && actual != expected
    {
        return false;
    }
    !contains_forbidden_field(value, 0)
}

fn contains_forbidden_field(value: &Value, depth: usize) -> bool {
    if depth > 16 {
        return true;
    }
    match value {
        Value::Object(map) => map.iter().any(|(key, val)| {
            FORBIDDEN_RECEIPT_FIELDS.contains(&key.as_str())
                || contains_forbidden_field(val, depth + 1)
        }),
        Value::Array(items) => items
            .iter()
            .any(|item| contains_forbidden_field(item, depth + 1)),
        _ => false,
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
                    RequestState::Pending | RequestState::Answered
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
