use super::{DispatchError, Frame, Receipt, Target};
use checklist_client::commands::{Error as ClientError, Machine};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) async fn publish_frame(
    service: &impl OutcomeSink,
    receipt: &Receipt,
    frame: &Frame,
) -> Result<bool, DispatchError> {
    let mut observation = json!({"delivery_id":receipt.delivery,"intent":receipt.intent,
        "original_message_id":receipt.message});
    let reply = match frame {
        Frame::Reply(body) => {
            if receipt
                .progress
                .lock()
                .expect("Claude receipt state")
                .reply_used
            {
                return Ok(false);
            }
            observation["kind"] = json!("claude_reply");
            observation["body"] = json!(body);
            true
        }
        Frame::Status(status) => {
            observation["kind"] = json!("claude_status");
            observation["status"] = json!(status);
            false
        }
    };
    // The wire route keys observations to the admitted intent and original message.
    // Replay the exact payload, including those keys, across ambiguous responses.
    let result = retry(async || service.observation(&receipt.target, &observation).await).await;
    if result.is_err() {
        let kind = if reply { "reply" } else { "status" };
        eprintln!(
            "Claude {kind} observation for delivery {} is uncertain after 3 attempts.",
            receipt.delivery
        );
    }
    let recorded = result?;
    if reply && recorded {
        receipt
            .progress
            .lock()
            .expect("Claude receipt state")
            .reply_used = true;
    }
    Ok(recorded)
}

pub(super) async fn record_uncertainty(
    service: &impl OutcomeSink,
    receipt: &Receipt,
    frame: &Frame,
) -> bool {
    let mut evidence = match frame {
        Frame::Status(status) => json!({
            "stage":"host_status_record_failed","failed_write":"delivery_host_status",
            "host_status":status,
        }),
        Frame::Reply(_) => json!({
            "stage":"native_reply_record_failed","failed_write":"native_reply_record",
        }),
    };
    evidence["attempts"] = json!(3);
    evidence["route_generation"] = json!(receipt.target.recipient_generation.to_string());
    let result = json!({"kind":"uncertain","receipt":evidence});
    if matches!(
        retry(async || service.result(receipt, &result).await).await,
        Ok(true)
    ) {
        return true;
    }
    eprintln!(
        "Claude observation uncertainty for delivery {} could not be saved; the callback remains staged.",
        receipt.delivery
    );
    false
}

async fn retry(
    mut record: impl AsyncFnMut() -> Result<bool, DispatchError>,
) -> Result<bool, DispatchError> {
    let mut result = record().await;
    for delay_ms in [50, 200] {
        if result.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        result = record().await;
    }
    result
}

pub(super) trait OutcomeSink {
    fn result(
        &self,
        receipt: &Receipt,
        result: &Value,
    ) -> impl Future<Output = Result<bool, DispatchError>>;
    fn observation(
        &self,
        target: &Target,
        observation: &Value,
    ) -> impl Future<Output = Result<bool, DispatchError>>;
}

impl OutcomeSink for Machine {
    async fn result(&self, receipt: &Receipt, result: &Value) -> Result<bool, DispatchError> {
        let response = self
            .delivery_result(
                &receipt.delivery.to_string(),
                json!({"target":receipt.target.wire(),"effect":{
                    "lease":receipt.lease,"intent":receipt.intent,"result":result,
                }}),
            )
            .await;
        record_response(response, |data| data["recorded"] == true)
    }

    async fn observation(
        &self,
        target: &Target,
        observation: &Value,
    ) -> Result<bool, DispatchError> {
        let response = self
            .observations(json!({"target":target.wire(),"observation":observation}))
            .await;
        record_response(response, Value::is_object)
    }
}

fn record_response(
    response: Result<Value, ClientError>,
    recorded: impl FnOnce(&Value) -> bool,
) -> Result<bool, DispatchError> {
    let response = match response {
        Ok(response) => response,
        Err(ClientError::Invalid(_)) => return Ok(false),
        Err(ClientError::Http(status))
            if status.is_client_error() && !matches!(status.as_u16(), 408 | 425 | 429) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    match response["error"]["code"].as_str() {
        None if response.get("data").is_some_and(recorded) => Ok(true),
        Some(
            "FORBIDDEN"
            | "INVALID_INPUT"
            | "LEASE_LOST"
            | "NOT_FOUND"
            | "CONFLICT"
            | "EFFECT_REQUIRES_RECONCILIATION",
        ) => Ok(false),
        _ => Err(DispatchError::InvalidReceipt),
    }
}
