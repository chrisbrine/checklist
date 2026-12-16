use checklist_client::commands::{Error, Machine, WakeContext, events::Sse};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct DeliveryHint {
    pub recipient_session_id: Uuid,
    pub message_id: Uuid,
    #[serde(default)]
    pub wake: Option<Wake>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Wake {
    pub delivery_id: Uuid,
    pub recipient_generation: i64,
    pub created_at: String,
    #[serde(default)]
    pub ticket_key: Option<String>,
    #[serde(default)]
    pub context: Option<WakeContext>,
}

impl DeliveryHint {
    pub(crate) fn inactive_body(&self) -> Value {
        json!({"recipient_session_id":self.recipient_session_id,"message_id":self.message_id})
    }
}

pub(crate) struct HintFrame {
    pub hint: Option<DeliveryHint>,
    pub checkpoint: String,
}

pub(crate) struct DeliveryHints(Sse);

impl DeliveryHints {
    pub(crate) async fn connect(
        machine: &Machine,
        checkpoint: Option<&str>,
    ) -> Result<Self, Error> {
        Ok(Self(machine.delivery_hint_stream(checkpoint, true).await?))
    }

    pub(crate) async fn next(&mut self) -> Result<Option<HintFrame>, Error> {
        self.0
            .next()
            .await?
            .map(|frame| {
                let checkpoint = frame
                    .id
                    .filter(|id| valid_checkpoint(id))
                    .ok_or(Error::Protocol("invalid container hint checkpoint"))?;
                let hint = match frame.event.as_str() {
                    "delivery" => Some(parse(&frame.data)?),
                    "ready" if frame.data == "{}" => None,
                    _ => return Err(Error::Protocol("invalid container hint event")),
                };
                Ok(HintFrame { hint, checkpoint })
            })
            .transpose()
    }
}

fn valid_checkpoint(id: &str) -> bool {
    id.len() == 59
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
}

fn parse(data: &str) -> Result<DeliveryHint, Error> {
    let hint: DeliveryHint =
        serde_json::from_str(data).map_err(|_| Error::Protocol("invalid container hint"))?;
    if hint.recipient_session_id.is_nil() || hint.message_id.is_nil() {
        return Err(Error::Protocol("invalid container hint identity"));
    }
    Ok(hint)
}

#[cfg(test)]
mod tests;
