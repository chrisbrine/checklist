use super::*;
use crate::identity::Pairing;
use checklist_domain::browser_write::{PROOF_PURPOSE, WriteInput};
use checklist_domain::{communication::rich_content::canonical_content, identity::Digest};
use serde_json::value::to_raw_value;
use std::borrow::Cow;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerChallenge {
    pub(crate) command_id: Uuid,
    pub(crate) command_admission: String,
    pub(crate) challenge_id: Uuid,
    pub(crate) envelope: OwnerEnvelope,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct OwnerEnvelope {
    #[serde(flatten)]
    base: Envelope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    grant_generation: Option<String>,
    login: String,
    web_origin: String,
    session_binding_sha256: String,
}

impl OwnerChallenge {
    pub(in crate::identity) fn validate(
        &self,
        pairing: &Pairing,
        method: &str,
        input: &WriteInput,
        session: &str,
    ) -> Result<()> {
        let base = &self.envelope.base;
        let now = OffsetDateTime::now_utc();
        let expiry_ok = OffsetDateTime::parse(&base.expires_at, &Rfc3339)
            .is_ok_and(|expiry| expiry > now && expiry <= now + time::Duration::seconds(60));
        let admission_ok = self
            .command_admission
            .strip_prefix("v1.")
            .is_some_and(|tag| wire::opaque(tag, 32));
        let expected_digest = payload_digest(method, input)?;
        if !expiry_ok
            || !admission_ok
            || self.challenge_id.is_nil()
            || self.command_id.is_nil()
            || !wire::opaque(&base.challenge_nonce, 32)
            || base.payload_sha256 != expected_digest.to_string()
            || !self.matches_command(method, input)
            || !self.envelope.matches_pairing(pairing, session)
        {
            return Err(Failure("browser owner challenge binding mismatch"));
        }
        Ok(())
    }

    fn matches_command(&self, method: &str, input: &WriteInput) -> bool {
        let base = &self.envelope.base;
        base.v == 1
            && base.purpose == PROOF_PURPOSE
            && base.method == method
            && base.project_id.as_deref() == input.project_id.as_deref()
            && base.command_id == self.command_id
            && base.challenge_id == self.challenge_id
            && input
                .command_id
                .as_ref()
                .is_none_or(|id| self.command_id.to_string() == *id)
    }
}

fn payload_digest(method: &str, input: &WriteInput) -> Result<Digest> {
    let mut args = Cow::Borrowed(&input.args);
    // Use the same content bytes the gateway serializes for the private API.
    if method == "message_send"
        && let Some(content) = input.args.get("content")
    {
        let raw =
            to_raw_value(content).map_err(|_| Failure("cannot encode browser message content"))?;
        let normalized = canonical_content(&raw)
            .map_err(|_| Failure("cannot normalize browser message content"))?;
        args.to_mut()["content"] = Value::String(normalized);
    }
    Digest::command_payload(method, input.project_id.as_deref(), &args)
        .map_err(|_| Failure("cannot digest browser owner command"))
}

impl OwnerEnvelope {
    fn matches_pairing(&self, pairing: &Pairing, session: &str) -> bool {
        let base = &self.base;
        let grant_ok = match (base.project_id.is_some(), self.grant_generation.as_deref()) {
            (true, Some(generation)) => generation_valid(generation),
            (false, None) => true,
            _ => false,
        };
        base.server_id == pairing.server_id
            && base.incarnation == pairing.incarnation
            && base.origin == pairing.api_origin
            && base.issuer_id == pairing.issuer_id
            && base.issuer_generation == pairing.issuer_generation
            && grant_ok
            && self.login == pairing.login
            && self.web_origin == pairing.browser_origin
            && self.session_binding_sha256 == super::hex_digest(session.as_bytes())
    }
}
