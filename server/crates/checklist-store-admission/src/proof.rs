use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_store_core::{Error, Identity};
use ring::{digest, hmac, rand};
use serde_json::{Value, json};
use std::{fmt, str::FromStr};
use uuid::Uuid;

const PROOF_PREFIX: &str = "v1.";
const PROOF_LIMIT: usize = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandId(Uuid);

impl CommandId {
    pub fn as_uuid(self) -> Uuid {
        self.0
    }

    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }
}

impl FromStr for CommandId {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Error> {
        Uuid::parse_str(value)
            .map(Self)
            .map_err(|_| Error::InvalidInput)
    }
}

impl fmt::Display for CommandId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(formatter)
    }
}

/// An independent secret for command admission, held outside the database.
/// Key and proof values deliberately implement neither Debug nor serialization.
pub struct AdmissionKey {
    mac: hmac::Key,
}

impl AdmissionKey {
    pub fn new(secret: &[u8; 32]) -> Self {
        Self {
            mac: hmac::Key::new(hmac::HMAC_SHA256, secret),
        }
    }

    pub fn generate() -> Result<Self, ring::error::Unspecified> {
        let source = rand::SystemRandom::new();
        Ok(Self {
            mac: hmac::Key::generate(hmac::HMAC_SHA256, &source)?,
        })
    }

    #[cfg(feature = "difftest-fixture")]
    pub fn same_key(&self, other: &Self) -> bool {
        let context = b"checklist:command-admission:key-comparison:v1";
        hmac::verify(&self.mac, context, hmac::sign(&other.mac, context).as_ref()).is_ok()
    }

    pub fn mint(&self, identity: Identity, principal: &str) -> Admission {
        self.mint_exact(identity, principal, CommandId::generate())
    }

    pub fn mint_exact(
        &self,
        identity: Identity,
        principal: &str,
        command_id: CommandId,
    ) -> Admission {
        let tag = hmac::sign(&self.mac, &message(identity, principal, command_id));
        let proof = format!("{PROOF_PREFIX}{}", URL_SAFE_NO_PAD.encode(tag.as_ref()));
        Admission { command_id, proof }
    }

    pub fn mint_observation(&self, identity: Identity, basis: &str) -> Admission {
        self.mint_exact(identity, basis, CommandId(Uuid::nil()))
    }

    pub fn verify(
        &self,
        identity: Identity,
        principal: &str,
        command_id: CommandId,
        proof: Option<&str>,
    ) -> Result<(), Error> {
        let proof = proof
            .filter(|proof| proof.len() <= PROOF_LIMIT && proof.is_ascii())
            .and_then(|proof| proof.strip_prefix(PROOF_PREFIX))
            .ok_or(Error::AdmissionRequired)?;
        let tag = URL_SAFE_NO_PAD
            .decode(proof)
            .map_err(|_| Error::AdmissionRequired)?;
        hmac::verify(&self.mac, &message(identity, principal, command_id), &tag)
            .map_err(|_| Error::AdmissionRequired)
    }
}

pub struct Admission {
    pub command_id: CommandId,
    proof: String,
}

impl Admission {
    pub fn proof(&self) -> &str {
        &self.proof
    }
}

fn message(identity: Identity, principal: &str, command_id: CommandId) -> Vec<u8> {
    let mut message = b"checklist:command-admission:v1\0".to_vec();
    message.extend(identity.server_id.as_bytes());
    message.extend(identity.incarnation.as_bytes());
    message.extend(command_id.as_uuid().as_bytes());
    // Fixed-width fields precede the final byte-exact principal.
    message.extend(principal.as_bytes());
    message
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandDigest([u8; 32]);

impl CommandDigest {
    pub fn from_normalized(
        method: &str,
        project: Option<&str>,
        args: &Value,
    ) -> Result<Self, Error> {
        let canonical = serde_jcs::to_vec(&json!({
            "method": method, "project_id": project, "args": args
        }))
        .map_err(|_| Error::InvalidInput)?;
        let bytes = digest::digest(&digest::SHA256, &canonical);
        let mut hash = [0; 32];
        hash.copy_from_slice(bytes.as_ref());
        Ok(Self(hash))
    }

    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}
