use checklist_client::commands::{
    Enrollment, Error, Machine,
    events::{self, DeliveryHintFrame, Sse},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryHint {
    pub recipient_session_id: Uuid,
    pub message_id: Uuid,
}

pub struct DeliveryHints(Sse);

pub type HintFrame = DeliveryHintFrame<DeliveryHint>;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NativeRecipient {
    pub session: Uuid,
    pub generation: i64,
}

impl NativeRecipient {
    pub fn enrolled(enrollment: &Enrollment) -> Option<Self> {
        let (issuer, generation) = enrollment.recipient_identity();
        let session = issuer.parse::<Uuid>().ok()?;
        let generation = generation.parse::<i64>().ok()?;
        (!session.is_nil() && generation > 0).then_some(Self {
            session,
            generation,
        })
    }
}

impl DeliveryHints {
    pub async fn connect(machine: &Machine, checkpoint: Option<&str>) -> Result<Self, Error> {
        if let Some(checkpoint) = checkpoint
            && !events::valid_delivery_hint_checkpoint(checkpoint)
        {
            return Err(Error::Protocol("invalid delivery hint checkpoint"));
        }
        Ok(Self(machine.delivery_hint_stream(checkpoint, false).await?))
    }

    pub async fn next(&mut self) -> Result<Option<HintFrame>, Error> {
        events::next_delivery_hint(&mut self.0, decode_desktop_hint).await
    }
}

fn decode_desktop_hint(payload: &str) -> Result<DeliveryHint, Error> {
    let parsed: DeliveryHint =
        serde_json::from_str(payload).map_err(|_| Error::Protocol("invalid delivery hint"))?;
    events::check_delivery_hint_ids(parsed.recipient_session_id, parsed.message_id)?;
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn delivery_hint_only_accepts_the_two_exact_non_nil_ids() {
        let id = Uuid::new_v4();
        let valid = json!({"recipient_session_id":id,"message_id":id});
        assert_eq!(
            decode_desktop_hint(&valid.to_string())
                .unwrap()
                .recipient_session_id,
            id
        );
        for (field, value) in [
            ("message_id", json!(Uuid::nil())),
            ("content", json!("fixture")),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(decode_desktop_hint(&invalid.to_string()).is_err());
        }
    }
}
