use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    digest::{SHA256, digest},
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{Failure, Result, private::Volume, wire};

mod owner;
pub(crate) use owner::OwnerChallenge;

pub(super) const PAIR_FINISH: &str = "/v1/auth/browser/pair/finish";
pub(super) const REFRESH_FINISH: &str = "/v1/auth/browser/token/refresh";
const KEY: &str = "browser_gateway_signing.pk8";

pub(super) struct SigningKey(EcdsaKeyPair);

impl SigningKey {
    #[cfg(test)]
    pub(super) fn fixture() -> Self {
        let rng = SystemRandom::new();
        let der = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        Self(
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der.as_ref(), &rng).unwrap(),
        )
    }

    pub(super) fn load(volume: &Volume, provision: bool) -> Result<Self> {
        let rng = SystemRandom::new();
        let bytes = match volume.load(KEY, 512)? {
            Some(bytes) => bytes,
            None if provision => {
                let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
                    .map_err(|_| Failure("cannot generate P-256 signing key"))?;
                volume.replace(KEY, key.as_ref())?;
                key.as_ref().to_vec()
            }
            None => return Err(Failure("browser signing key has not been provisioned")),
        };
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &bytes, &rng)
            .map(Self)
            .map_err(|_| Failure("invalid browser signing key"))
    }

    pub(super) fn public_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0.public_key().as_ref())
    }

    pub(super) fn fingerprint(&self) -> String {
        hex_digest(self.0.public_key().as_ref())
    }

    pub(super) fn sign(&self, mut envelope: Envelope) -> Result<Value> {
        envelope.command_id = Uuid::new_v4();
        let signature = self.sign_canonical(&envelope)?;
        Ok(json!({
            "challenge_id": envelope.challenge_id,
            "command_id": envelope.command_id,
            "signature": signature,
        }))
    }

    pub(super) fn sign_canonical(&self, envelope: &impl Serialize) -> Result<String> {
        let canonical =
            serde_jcs::to_vec(envelope).map_err(|_| Failure("cannot encode signing envelope"))?;
        let signature = self
            .0
            .sign(&SystemRandom::new(), &canonical)
            .map_err(|_| Failure("cannot sign browser challenge"))?;
        Ok(URL_SAFE_NO_PAD.encode(signature.as_ref()))
    }
}

#[derive(Deserialize)]
pub(super) struct Challenge {
    #[serde(flatten)]
    pub(super) envelope: Envelope,
    pub(super) approval_id: Option<Uuid>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Envelope {
    v: u8,
    purpose: String,
    pub(super) server_id: Uuid,
    pub(super) incarnation: Uuid,
    origin: String,
    issuer_id: String,
    pub(super) issuer_generation: String,
    challenge_id: Uuid,
    challenge_nonce: String,
    expires_at: String,
    method: String,
    project_id: Option<String>,
    command_id: Uuid,
    payload_sha256: String,
}

impl Envelope {
    pub(super) fn validate(
        &self,
        purpose: &str,
        path: &str,
        origin: &str,
        issuer: &str,
    ) -> Result<()> {
        let now = OffsetDateTime::now_utc();
        let expiry_ok = OffsetDateTime::parse(&self.expires_at, &Rfc3339)
            .is_ok_and(|expiry| expiry > now && expiry <= now + time::Duration::seconds(120));
        if self.v != 1
            || self.purpose != purpose
            || self.method != format!("POST {path}")
            || self.issuer_id != issuer
            || self.origin != origin
            || !self.challenge_fields_valid(expiry_ok)
        {
            return Err(Failure("browser authentication challenge binding mismatch"));
        }
        Ok(())
    }

    fn challenge_fields_valid(&self, expiry_ok: bool) -> bool {
        self.project_id.is_none()
            && self.command_id.is_nil()
            && !self.challenge_id.is_nil()
            && !self.server_id.is_nil()
            && !self.incarnation.is_nil()
            && wire::opaque(&self.challenge_nonce, 32)
            && expiry_ok
            && generation_valid(&self.issuer_generation)
            && sha256_hex(&self.payload_sha256)
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn sha256_hex(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn generation_valid(text: &str) -> bool {
    text.parse::<i64>()
        .is_ok_and(|value| value > 0 && value.to_string() == text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};

    #[test]
    fn signs_the_browser_envelope_with_sec1_key_and_jcs_command_binding() {
        let issuer = Uuid::new_v4();
        let nonce = wire::random::<32>().unwrap();
        let origin = "https://checklist.nalgrove.home.arpa:8443";
        let expires = OffsetDateTime::now_utc() + time::Duration::seconds(45);
        let mut challenge = json!({
            "v": 1,
            "purpose": "token_refresh",
            "server_id": Uuid::new_v4(),
            "incarnation": Uuid::new_v4(),
            "origin": origin,
            "issuer_id": issuer,
            "issuer_generation": "1",
            "challenge_id": Uuid::new_v4(),
            "challenge_nonce": nonce,
            "expires_at": expires.format(&Rfc3339).unwrap(),
            "method": format!("POST {REFRESH_FINISH}"),
            "project_id": null,
            "command_id": Uuid::nil(),
            "payload_sha256": "11".repeat(32),
        });
        let parsed: Challenge = wire::decode(challenge.to_string().as_bytes()).unwrap();
        parsed
            .envelope
            .validate("token_refresh", REFRESH_FINISH, origin, &issuer.to_string())
            .unwrap();
        let key = SigningKey::fixture();
        let proof = key.sign(parsed.envelope).unwrap();
        assert_eq!(proof["challenge_id"], challenge["challenge_id"]);
        challenge["command_id"] = proof["command_id"].clone();
        let message = serde_jcs::to_vec(&challenge).unwrap();
        let public_key = URL_SAFE_NO_PAD.decode(key.public_key()).unwrap();
        let signature = URL_SAFE_NO_PAD
            .decode(proof["signature"].as_str().unwrap())
            .unwrap();
        assert_eq!(public_key.len(), 65);
        assert_eq!(public_key[0], 4);
        assert_eq!(key.fingerprint().len(), 64);
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, public_key)
            .verify(&message, &signature)
            .unwrap();
    }
}
