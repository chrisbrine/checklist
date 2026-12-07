use super::*;
use crate::commands::mcp::{CallMetadata, channel::CONVERSATION_PROOF_TOOL};
use checklist_domain::identity::ConversationProofTarget;
use ring::rand::SecureRandom;
use std::io;
use tokio::time::{Instant, timeout_at};

const DEADLINE: Duration = Duration::from_secs(60);
const PURPOSE: &str = "agent_enroll";
const METHOD: &str = "POST /v1/auth/agents/enroll";

/// An opaque, single-use attempt owned by the broker. Only the sealed value
/// can leave that trust boundary until the isolated shim returns it.
pub struct PendingConversationProof {
    wire: SealedChallenge,
    key: [u8; 32],
    binding: BrokerBinding,
    target: ConversationProofTarget,
    deadline: Instant,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedChallenge {
    envelope: Envelope,
    sealed_challenge: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    jsonrpc: String,
    id: Value,
    method: String,
    params: Params,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    name: String,
    arguments: Arguments,
    #[serde(rename = "_meta")]
    meta: Option<CallMetadata>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    sealed_challenge: String,
}

pub fn validate_conversation_proof_reply(bytes: &[u8]) -> Result<(), Error> {
    let _ = parse_reply(bytes)?;
    Ok(())
}

fn parse_reply(bytes: &[u8]) -> Result<Reply, Error> {
    let invalid = || Error::Protocol("invalid conversation proof reply");
    if bytes.len() > 4096 {
        return Err(invalid());
    }
    let reply: Reply = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if reply.jsonrpc != "2.0"
        || reply.method != "tools/call"
        || reply.params.name != CONVERSATION_PROOF_TOOL
        || !(reply.id.is_string() || reply.id.is_i64() || reply.id.is_u64())
    {
        return Err(invalid());
    }
    Ok(reply)
}

impl PendingConversationProof {
    pub fn sealed_challenge(&self) -> &str {
        &self.wire.sealed_challenge
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn reply_id(&self, bytes: &[u8]) -> Result<Value, Error> {
        let reply = parse_reply(bytes)?;
        let meta = reply.params.meta;
        let matches_channel =
            if self.binding.conversation_proof_binding() == Some("host_thread_meta") {
                meta.and_then(|meta| meta.thread)
                    .is_some_and(|thread| self.binding.conversation == thread.to_string())
            } else {
                meta.is_none()
            };
        if !matches_channel || reply.params.arguments.sealed_challenge != self.sealed_challenge() {
            return Err(Error::Protocol("invalid conversation proof reply"));
        }
        Ok(reply.id)
    }
}

fn require_current(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "conversation proof expired",
        ));
    }
    Ok(())
}

impl Machine {
    /// Check the full native binding at the send boundary for the sealed challenge.
    pub async fn issue_conversation_proof(
        &self,
        binding: &BrokerBinding,
        target: ConversationProofTarget,
        verify_binding: impl AsyncFnOnce() -> io::Result<()>,
    ) -> io::Result<PendingConversationProof> {
        let deadline = Instant::now() + DEADLINE;
        let (key, request) = self
            .proof_request(binding, &target)
            .map_err(io::Error::other)?;
        let wire: SealedChallenge = timeout_at(deadline, async {
            verify_binding().await?;
            require_current(deadline)?;
            read_success(request).await.map_err(io::Error::other)
        })
        .await??;
        self.check_sealed_challenge(&wire)
            .map_err(io::Error::other)?;
        Ok(PendingConversationProof {
            wire,
            key,
            binding: binding.clone(),
            target,
            deadline,
        })
    }

    fn proof_request(
        &self,
        binding: &BrokerBinding,
        target: &ConversationProofTarget,
    ) -> Result<([u8; 32], reqwest::RequestBuilder), Error> {
        binding
            .validate()
            .map_err(|_| Error::Invalid("invalid broker binding"))?;
        binding
            .validate_conversation_proof(target)
            .map_err(|_| Error::Invalid("invalid conversation proof target"))?;
        let mut key = [0; 32];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| Error::Invalid("conversation proof key generation failed"))?;
        let start = self.post(&["v1", "auth", "agents", "challenge"])?;
        let body = json!({"binding":binding,"conversation_proof":target,"opening_key":encode_secret(&key)});
        Ok((key, with_json(start, &body)?))
    }

    fn check_sealed_challenge(&self, wire: &SealedChallenge) -> Result<(), Error> {
        let envelope = &wire.envelope;
        self.server.check_origin(&envelope.origin)?;
        let machine = self.credential()?;
        if envelope.v != 1
            || envelope.server_id != self.installation.server_id
            || envelope.incarnation != self.installation.incarnation
            || envelope.purpose != PURPOSE
            || envelope.method != METHOD
            || envelope.project_id.is_some()
            || envelope.issuer_id != machine.issuer_id
            || envelope.issuer_generation != machine.issuer_generation
            || !envelope.command_id.is_nil()
            || envelope.challenge_id.is_nil()
            || !envelope.challenge_nonce.is_empty()
            || decode_secret::<60>(&wire.sealed_challenge).is_err()
        {
            return Err(Error::Protocol("conversation proof binding mismatch"));
        }
        Ok(())
    }

    /// Read the reply from the pinned shim. The verifier rechecks isolation,
    /// target and the successful delivery on the trusted transport before signing.
    pub async fn finish_conversation_proof(
        &self,
        mut pending: PendingConversationProof,
        reply: &[u8],
        verify_delivery: impl AsyncFnOnce() -> io::Result<()>,
    ) -> io::Result<(Value, Enrollment)> {
        let id = pending.reply_id(reply).map_err(io::Error::other)?;
        self.check_sealed_challenge(&pending.wire)
            .map_err(io::Error::other)?;
        require_current(pending.deadline)?;
        timeout_at(pending.deadline, async {
            verify_delivery().await?;
            require_current(pending.deadline)?;
            let enrollment = self
                .complete_conversation_proof(&mut pending)
                .await
                .map_err(io::Error::other)?;
            Ok((id, enrollment))
        })
        .await?
    }

    async fn complete_conversation_proof(
        &self,
        pending: &mut PendingConversationProof,
    ) -> Result<Enrollment, Error> {
        let envelope = &mut pending.wire.envelope;
        envelope
            .open_conversation_proof(&pending.key, &pending.wire.sealed_challenge)
            .map_err(|_| Error::Protocol("invalid sealed conversation proof"))?;
        let id = envelope.challenge_id;
        let (command_id, signature) = self.key.sign(envelope.clone())?;
        let finish = self.post(&["v1", "auth", "agents", "enroll"])?;
        let body = json!({"conversation_proof":pending.target, "enrollment":{
            "challenge_id":id, "command_id":command_id, "binding":pending.binding,
            "signature":signature
        }});
        let credentials = read_success(with_json(finish, &body)?).await?;
        self.enrollment(credentials, &pending.binding, None)
    }
}

#[cfg(test)]
mod tests;
