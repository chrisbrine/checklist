use checklist_client::commands::{Enrollment, Error, Machine, events::Sse};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryHint {
    pub recipient_session_id: Uuid,
    pub message_id: Uuid,
}

pub struct DeliveryHints(Sse);

pub struct HintFrame {
    pub hint: Option<DeliveryHint>,
    pub checkpoint: String,
}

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
        if let Some(checkpoint) = checkpoint {
            validate_checkpoint(checkpoint)?;
        }
        Ok(Self(machine.delivery_hint_stream(checkpoint, false).await?))
    }

    pub async fn next(&mut self) -> Result<Option<HintFrame>, Error> {
        self.0
            .next()
            .await?
            .map(|frame| {
                let checkpoint = frame
                    .id
                    .ok_or(Error::Protocol("delivery hint is missing its checkpoint"))?;
                validate_checkpoint(&checkpoint)?;
                let hint = match frame.event.as_str() {
                    "delivery" => Some(parse(&frame.data)?),
                    "ready" if frame.data == "{}" => None,
                    _ => return Err(Error::Protocol("invalid delivery hint event")),
                };
                Ok(HintFrame { hint, checkpoint })
            })
            .transpose()
    }
}

fn validate_checkpoint(checkpoint: &str) -> Result<(), Error> {
    (checkpoint.len() == 59
        && checkpoint
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)))
    .then_some(())
    .ok_or(Error::Protocol("invalid delivery hint checkpoint"))
}

fn parse(data: &str) -> Result<DeliveryHint, Error> {
    let hint: DeliveryHint =
        serde_json::from_str(data).map_err(|_| Error::Protocol("invalid delivery hint"))?;
    if hint.recipient_session_id.is_nil() || hint.message_id.is_nil() {
        return Err(Error::Protocol("invalid delivery hint identity"));
    }
    Ok(hint)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn delivery_hint_only_accepts_the_two_exact_non_nil_ids() {
        let id = Uuid::new_v4();
        let valid = json!({"recipient_session_id":id,"message_id":id});
        assert_eq!(parse(&valid.to_string()).unwrap().recipient_session_id, id);
        for (field, value) in [
            ("message_id", json!(Uuid::nil())),
            ("content", json!("fixture")),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = value;
            assert!(parse(&invalid.to_string()).is_err());
        }
    }
}
