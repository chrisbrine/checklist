use super::*;
use crate::commands::mcp::channel::CONVERSATION_PROOF_TOOL;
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

    fn require_current(&self) -> io::Result<()> {
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "conversation proof expired",
            ));
        }
        Ok(())
    }

    fn reply_id(&self, bytes: &[u8]) -> Result<Value, Error> {
        let reply = parse_reply(bytes)?;
        if reply.params.arguments.sealed_challenge != self.sealed_challenge() {
            return Err(Error::Protocol("invalid conversation proof reply"));
        }
        Ok(reply.id)
    }
}

impl Machine {
    /// The caller pins the native target and current private endpoint before issuing.
    pub async fn issue_conversation_proof(
        &self,
        binding: &BrokerBinding,
        target: ConversationProofTarget,
    ) -> Result<PendingConversationProof, Error> {
        let deadline = Instant::now() + DEADLINE;
        binding
            .validate()
            .map_err(|_| Error::Invalid("invalid broker binding"))?;
        binding
            .validate_conversation_proof(&target)
            .map_err(|_| Error::Invalid("invalid conversation proof target"))?;
        let mut key = [0; 32];
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| Error::Invalid("conversation proof key generation failed"))?;
        let start = self.post(&["v1", "auth", "agents", "challenge"])?;
        let body = json!({"binding":binding,"conversation_proof":target,"opening_key":encode_secret(&key)});
        let wire: SealedChallenge = timeout_at(deadline, read_success(with_json(start, &body)?))
            .await
            .map_err(|_| Error::Protocol("conversation proof expired"))??;
        self.check_sealed_challenge(&wire)?;
        Ok(PendingConversationProof {
            wire,
            key,
            binding: binding.clone(),
            target,
            deadline,
        })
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
        pending.require_current()?;
        timeout_at(pending.deadline, async {
            verify_delivery().await?;
            pending.require_current()?;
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
mod tests {
    use super::*;
    use crate::transport::Trust;

    #[test]
    fn sealed_proof_is_pinned_to_origin_installation_and_machine() {
        let (machine, challenge) = fixture();
        assert!(machine.check_sealed_challenge(&challenge).is_ok());
        let original = serde_json::to_value(&challenge.envelope).unwrap();
        for (field, value) in [
            ("origin", json!("https://other.test")),
            ("server_id", json!(Uuid::new_v4())),
            ("incarnation", json!(Uuid::new_v4())),
            ("issuer_id", json!("other-machine")),
            ("issuer_generation", json!("2")),
            ("command_id", json!(Uuid::new_v4())),
            ("challenge_nonce", json!(encode_secret(&[1; 32]))),
        ] {
            let mut changed = original.clone();
            changed[field] = value;
            let wrong = SealedChallenge {
                envelope: serde_json::from_value(changed).unwrap(),
                sealed_challenge: challenge.sealed_challenge.clone(),
            };
            assert!(machine.check_sealed_challenge(&wrong).is_err(), "{field}");
        }
    }

    #[test]
    fn proof_reply_parser_rejects_duplicate_fields_and_alternate_tools() {
        let valid = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"checklist_conversation_proof","arguments":{"sealed_challenge":"fixture"}}}"#;
        assert!(validate_conversation_proof_reply(valid).is_ok());
        let text = std::str::from_utf8(valid).unwrap();
        for invalid in [
            text.replace("\"id\":1", "\"id\":2,\"id\":1"),
            text.replace("\"id\":1", "\"id\":null"),
            text.replace("checklist_conversation_proof", "message_ack"),
            text.replace(
                "\"sealed_challenge\"",
                "\"peer\":\"sibling\",\"sealed_challenge\"",
            ),
        ] {
            assert!(validate_conversation_proof_reply(invalid.as_bytes()).is_err());
        }
    }

    fn fixture() -> (Machine, SealedChallenge) {
        let installation = Installation {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        let origin = "https://proof.test";
        let secret = encode_secret(&[7; 32]);
        let access_id = Uuid::new_v4();
        let refresh_id = Uuid::new_v4();
        let credentials = json!({
            "issuer_id":"fixture-machine", "issuer_generation":"1", "audience":"machine",
            "access_token":format!("machine.access.{access_id}.{secret}"),
            "refresh_token":format!("machine.refresh.{refresh_id}.{secret}"), "expires_in":60
        });
        let key =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .unwrap();
        let machine = Machine::resume(
            Server::new(origin, Trust::Platform).unwrap(),
            origin,
            installation,
            Attestor::from_pkcs8(key.as_ref()).unwrap(),
            credentials,
        )
        .unwrap();
        let envelope = Envelope {
            v: 1,
            purpose: PURPOSE.into(),
            method: METHOD.into(),
            server_id: installation.server_id,
            incarnation: installation.incarnation,
            origin: origin.into(),
            issuer_id: "fixture-machine".into(),
            issuer_generation: "1".into(),
            challenge_id: Uuid::new_v4(),
            challenge_nonce: String::new(),
            expires_at: "2026-12-04T03:00:00Z".into(),
            project_id: None,
            command_id: Uuid::nil(),
            payload_sha256: Digest::hash(b"fixture"),
        };
        (
            machine,
            SealedChallenge {
                envelope,
                sealed_challenge: encode_secret(&[2; 60]),
            },
        )
    }
}
