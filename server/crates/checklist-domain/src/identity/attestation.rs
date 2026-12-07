use super::{Digest, Envelope, PublicKey, decode_secret, encode_secret};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use serde::Deserialize;
use uuid::Uuid;

#[derive(Debug)]
pub enum AttestationError {
    Invalid(&'static str),
    Protocol(&'static str),
}

impl std::fmt::Display for AttestationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::Protocol(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for AttestationError {}

/// Independently approved identity of the installation at the selected origin.
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Installation {
    pub server_id: Uuid,
    pub incarnation: Uuid,
}

pub struct Attestor(EcdsaKeyPair);

impl Attestor {
    pub fn generate_key() -> Result<Vec<u8>, AttestationError> {
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .map(|key| key.as_ref().to_vec())
            .map_err(|_| AttestationError::Invalid("Mac attestor generation failed"))
    }

    pub fn from_pkcs8(bytes: &[u8]) -> Result<Self, AttestationError> {
        EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            bytes,
            &SystemRandom::new(),
        )
        .map(Self)
        .map_err(|_| AttestationError::Invalid("invalid machine attestor"))
    }

    pub fn fingerprint(&self) -> Digest {
        self.public_key().fingerprint()
    }

    pub fn public_key(&self) -> PublicKey {
        PublicKey::from_sec1(self.0.public_key().as_ref()).expect("P-256 public key")
    }

    pub fn sign(&self, mut envelope: Envelope) -> Result<(Uuid, String), AttestationError> {
        if !envelope.command_id.is_nil() {
            return Err(AttestationError::Protocol(
                "unexpected command ID in authentication challenge",
            ));
        }
        envelope.command_id = Uuid::new_v4();
        Ok((envelope.command_id, self.sign_envelope(&envelope)?))
    }

    pub fn sign_envelope(&self, envelope: &Envelope) -> Result<String, AttestationError> {
        let message = envelope
            .message()
            .map_err(|_| AttestationError::Protocol("invalid challenge"))?;
        let signature = self
            .0
            .sign(&SystemRandom::new(), &message)
            .map_err(|_| AttestationError::Invalid("machine attestation failed"))?;
        Ok(encode_secret(signature.as_ref()))
    }
}

impl Installation {
    pub fn accepts_challenge(self, envelope: &Envelope, purpose: &str, method: &str) -> bool {
        envelope.v == 1
            && envelope.server_id == self.server_id
            && envelope.incarnation == self.incarnation
            && envelope.purpose == purpose
            && envelope.method == method
            && envelope.project_id.is_none()
            && decode_secret::<32>(&envelope.challenge_nonce).is_ok()
    }
}
