use checklist_client::commands::{
    Error, Machine, WakeContext,
    events::{self, DeliveryHintFrame, Sse},
};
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

pub(crate) type HintFrame = DeliveryHintFrame<DeliveryHint>;

pub(crate) struct DeliveryHints(Sse);

impl DeliveryHints {
    pub(crate) async fn connect(
        machine: &Machine,
        checkpoint: Option<&str>,
    ) -> Result<Self, Error> {
        Ok(Self(machine.delivery_hint_stream(checkpoint, true).await?))
    }

    pub(crate) async fn next(&mut self) -> Result<Option<HintFrame>, Error> {
        events::next_delivery_hint(&mut self.0, parse).await
    }
}

fn parse(data: &str) -> Result<DeliveryHint, Error> {
    let hint: DeliveryHint =
        serde_json::from_str(data).map_err(|_| Error::Protocol("invalid container hint"))?;
    events::check_delivery_hint_ids(hint.recipient_session_id, hint.message_id)?;
    Ok(hint)
}

#[cfg(test)]
mod tests;
