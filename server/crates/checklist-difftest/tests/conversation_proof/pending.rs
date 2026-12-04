use checklist_api::identity::StrictJson;
use checklist_client::commands::mcp::channel::{CONVERSATION_PROOF_TOOL, read_frame};
use checklist_domain::identity::{Envelope, InvalidIdentity, decode_secret};
use serde_json::Value;
use std::{io, time::Duration};
use tokio::{
    io::AsyncBufRead,
    time::{Instant, timeout_at},
};

const MAX_REPLY: usize = 1024;

/// Models a broker-owned attempt on an independently pinned fixture channel.
pub(super) struct PendingConversationProof {
    envelope: Envelope,
    sealed_challenge: String,
    opening_key: [u8; 32],
    deadline: Instant,
}

impl PendingConversationProof {
    pub(super) fn new(
        response: Value,
        opening_key: [u8; 32],
        deadline: Instant,
    ) -> io::Result<Self> {
        if object_size(&response) != Some(2) {
            return Err(invalid_reply());
        }
        let envelope: Envelope =
            serde_json::from_value(response["envelope"].clone()).map_err(|_| invalid_reply())?;
        let sealed = response["sealed_challenge"]
            .as_str()
            .ok_or_else(invalid_reply)?;
        if !envelope.challenge_nonce.is_empty() || decode_secret::<60>(sealed).is_err() {
            return Err(invalid_reply());
        }
        Ok(Self {
            envelope,
            sealed_challenge: sealed.to_owned(),
            opening_key,
            deadline: deadline.min(Instant::now() + Duration::from_secs(60)),
        })
    }

    pub(super) fn sealed_challenge(&self) -> &str {
        &self.sealed_challenge
    }

    /// Consume this attempt on the pinned peer's reply stream. The verifier
    /// checks current isolation and the exact target's transport receipt.
    /// The returned envelope is ready for trusted signing, separate from the
    /// local tool response and any remote message acknowledgment.
    pub(super) async fn accept_reply(
        mut self,
        reader: &mut (impl AsyncBufRead + Unpin),
        verify_exact_delivery: impl AsyncFnOnce() -> io::Result<()>,
    ) -> io::Result<(Value, Envelope)> {
        let deadline = self.deadline;
        timeout_at(deadline, async {
            check_deadline(deadline)?;
            let request = read_frame(reader, MAX_REPLY)
                .await?
                .ok_or_else(invalid_reply)?;
            let id = exact_reply_id(&request, &self.sealed_challenge)?;
            verify_exact_delivery().await?;
            check_deadline(deadline)?;
            open(
                &mut self.envelope,
                &self.opening_key,
                &self.sealed_challenge,
            )
            .map_err(|_| invalid_reply())?;
            Ok((id, self.envelope))
        })
        .await
        .map_err(io::Error::other)?
    }
}

pub(super) fn open(
    envelope: &mut Envelope,
    key: &[u8; 32],
    sealed: &str,
) -> Result<(), InvalidIdentity> {
    envelope.open_conversation_proof(key, sealed)
}

fn check_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "conversation proof expired",
        ));
    }
    Ok(())
}

fn exact_reply_id(request: &[u8], expected: &str) -> io::Result<Value> {
    let StrictJson(reply) = serde_json::from_slice(request).map_err(|_| invalid_reply())?;
    let params = &reply["params"];
    let arguments = &params["arguments"];
    let id = &reply["id"];
    if object_size(&reply) != Some(4)
        || object_size(params) != Some(2)
        || object_size(arguments) != Some(1)
        || reply["jsonrpc"] != "2.0"
        || reply["method"] != "tools/call"
        || params["name"] != CONVERSATION_PROOF_TOOL
        || arguments["sealed_challenge"] != expected
        || !(id.is_string() || id.is_i64() || id.is_u64())
    {
        return Err(invalid_reply());
    }
    Ok(id.clone())
}

fn object_size(value: &Value) -> Option<usize> {
    value.as_object().map(serde_json::Map::len)
}

fn invalid_reply() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid conversation proof reply",
    )
}
