mod hints;
pub use hints::{DeliveryHint, DeliveryHints, HintFrame, NativeRecipient};

use checklist_client::commands::{Error as ClientError, Machine};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub mod lifecycle;

pub const MAX_CONTENT: usize = 128 * 1024;

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Provider {
    Codex,
    Claude,
}

#[derive(Clone, Eq, PartialEq)]
pub struct Target {
    pub project_id: String,
    pub session_id: String,
    pub recipient_generation: i64,
    pub installation: String,
    pub conversation: Uuid,
    pub provider: Provider,
}

impl Target {
    pub fn wire(&self) -> Value {
        json!({
            "project_id":self.project_id,"session_id":self.session_id,
            "recipient_generation":self.recipient_generation,"installation":self.installation,
            "conversation":self.conversation,
            "provider":match self.provider { Provider::Codex => "codex", Provider::Claude => "claude" },
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeasedNote {
    pub delivery_id: Uuid,
    pub message_id: Uuid,
    created_at: String,
    author: String,
    origin: String,
    body: String,
    pub reply_allowed: bool,
    pub lease: Uuid,
    lease_until: String,
}

impl LeasedNote {
    pub fn content(&self) -> Option<String> {
        if self.body.trim().is_empty() || self.body.contains('\0') {
            return None;
        }
        let content = format!(
            "Checklist note {} from {} ({}), originally sent {}.\n{}",
            self.message_id, self.author, self.origin, self.created_at, self.body
        );
        (content.len() <= MAX_CONTENT && !content.contains('\0')).then_some(content)
    }

    pub fn deadline(&self, now: time::OffsetDateTime) -> Option<Instant> {
        let end = time::OffsetDateTime::parse(
            &self.lease_until,
            &time::format_description::well_known::Rfc3339,
        )
        .ok()?;
        let duration = Duration::try_from(end - now).ok()?;
        Instant::now().checked_add(duration.min(Duration::from_secs(30)))
    }
}

#[derive(Debug)]
pub enum DispatchError {
    Client(ClientError),
    InvalidReceipt,
}

impl From<ClientError> for DispatchError {
    fn from(value: ClientError) -> Self {
        Self::Client(value)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Dispatch {
    NoJob,
    Pickup,
    Accepted,
    TransportWritten,
    Uncertain,
}

pub fn before_deadline(deadline: Instant) -> bool {
    Instant::now() < deadline
}

pub async fn claim(
    machine: &Machine,
    target: &Target,
    message: Option<Uuid>,
) -> Result<Option<LeasedNote>, DispatchError> {
    let action = match message {
        Some(message_id) => json!({"action":"claim_hint","message_id":message_id}),
        None => json!({"action":"claim"}),
    };
    let value = machine
        .lease(json!({"target":target.wire(),"lease":action}))
        .await?;
    serde_json::from_value(
        value
            .get("data")
            .ok_or(DispatchError::InvalidReceipt)?
            .clone(),
    )
    .map_err(|_| DispatchError::InvalidReceipt)
}

pub async fn release(
    machine: &Machine,
    target: &Target,
    note: &LeasedNote,
) -> Result<(), DispatchError> {
    let response = machine
        .lease(json!({"target":target.wire(),"lease":{
            "action":"release","delivery_id":note.delivery_id,"lease":note.lease,
        }}))
        .await?;
    accepted(&response, "released")
}

#[derive(Deserialize)]
pub struct Admission {
    pub intent: Uuid,
    #[serde(default)]
    pub reply_allowed: bool,
}

pub async fn admit(
    machine: &Machine,
    target: &Target,
    note: &LeasedNote,
) -> Result<Admission, DispatchError> {
    let response = machine
        .lease(json!({"target":target.wire(),"lease":{
            "action":"admit","delivery_id":note.delivery_id,"lease":note.lease,
        }}))
        .await?;
    serde_json::from_value(response["data"].clone()).map_err(|_| DispatchError::InvalidReceipt)
}

pub async fn result(
    machine: &Machine,
    target: &Target,
    note: &LeasedNote,
    intent: Uuid,
    result: Value,
) -> Result<(), DispatchError> {
    result_for(
        machine,
        target,
        note.delivery_id,
        note.lease,
        intent,
        result,
    )
    .await
}

async fn result_for(
    machine: &Machine,
    target: &Target,
    delivery: Uuid,
    lease: Uuid,
    intent: Uuid,
    result: Value,
) -> Result<(), DispatchError> {
    let response = machine
        .delivery_result(
            &delivery.to_string(),
            json!({"target":target.wire(),"effect":{
                "lease":lease,"intent":intent,"result":result,
            }}),
        )
        .await?;
    accepted(&response, "recorded")
}

pub fn accepted(response: &Value, field: &str) -> Result<(), DispatchError> {
    if response["data"][field] == true {
        Ok(())
    } else {
        Err(DispatchError::InvalidReceipt)
    }
}
