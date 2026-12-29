use super::InvalidIdentity;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use proof_jcs::{HashWriter, write_command_payload};
use ring::{digest, signature};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use std::fmt;
use uuid::Uuid;

#[path = "proof_jcs.rs"]
mod proof_jcs;

/// Configured canonical HTTPS origin. It is never derived from a request header.
#[derive(Clone)]
pub struct Origin(String);

impl Origin {
    pub fn parse(value: &str) -> Result<Self, InvalidIdentity> {
        let host_port = value.strip_prefix("https://").ok_or(InvalidIdentity)?;
        let (host, port) = if host_port.starts_with('[') {
            let (ip, suffix) = host_port.split_once(']').ok_or(InvalidIdentity)?;
            let ip = ip[1..]
                .parse::<std::net::Ipv6Addr>()
                .map_err(|_| InvalidIdentity)?;
            let host = format!("[{ip}]");
            let port = if suffix.is_empty() {
                None
            } else {
                Some(suffix.strip_prefix(':').ok_or(InvalidIdentity)?)
            };
            (host, port)
        } else {
            let (host, port) = host_port
                .split_once(':')
                .map_or((host_port, None), |(host, port)| (host, Some(port)));
            if host.len() > 253
                || !host.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                })
            {
                return Err(InvalidIdentity);
            }
            (host.to_owned(), port)
        };
        let canonical = match port {
            Some(port) => {
                let port = port.parse::<u16>().map_err(|_| InvalidIdentity)?;
                if port == 0 || port == 443 {
                    return Err(InvalidIdentity);
                }
                format!("https://{host}:{port}")
            }
            None => format!("https://{host}"),
        };
        if canonical != value {
            return Err(InvalidIdentity);
        }
        Ok(Self(canonical))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub fn encode_secret(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn decode_secret<const N: usize>(text: &str) -> Result<[u8; N], InvalidIdentity> {
    if text.len() != (N * 8).div_ceil(6) {
        return Err(InvalidIdentity);
    }
    let mut bytes = [0; N];
    if URL_SAFE_NO_PAD
        .decode_slice(text, &mut bytes)
        .map_err(|_| InvalidIdentity)?
        != N
    {
        return Err(InvalidIdentity);
    }
    Ok(bytes)
}

#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub struct Digest([u8; 32]);

impl Digest {
    /// Lowercase hex text of exactly `length` digits.
    pub fn valid_hex(value: &str, length: usize) -> bool {
        value.len() == length
            && value
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }

    pub fn hash(bytes: &[u8]) -> Self {
        Self::from_slice(digest::digest(&digest::SHA256, bytes).as_ref())
            .expect("SHA-256 has a fixed 32-byte output")
    }

    pub fn canonical(value: &impl Serialize) -> Result<Self, InvalidIdentity> {
        let mut writer = HashWriter(digest::Context::new(&digest::SHA256));
        serde_jcs::to_writer(&mut writer, value).map_err(|_| InvalidIdentity)?;
        Self::from_slice(writer.0.finish().as_ref())
    }

    pub fn command_payload(
        method: &str,
        project: Option<&str>,
        args: &Value,
    ) -> Result<Self, InvalidIdentity> {
        let mut writer = HashWriter(digest::Context::new(&digest::SHA256));
        write_command_payload(&mut writer, method, project, args).map_err(|_| InvalidIdentity)?;
        Self::from_slice(writer.0.finish().as_ref())
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Self, InvalidIdentity> {
        Ok(Self(bytes.try_into().map_err(|_| InvalidIdentity)?))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl Serialize for Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Digest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if !Digest::valid_hex(&text, 64) {
            return Err(serde::de::Error::custom(InvalidIdentity));
        }
        let mut bytes = [0; 32];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)
                .map_err(serde::de::Error::custom)?;
        }
        Ok(Self(bytes))
    }
}

#[derive(Clone, Copy)]
pub struct PublicKey([u8; 65]);

impl PublicKey {
    pub fn from_sec1(bytes: &[u8]) -> Result<Self, InvalidIdentity> {
        if bytes.first() != Some(&4) {
            return Err(InvalidIdentity);
        }
        Ok(Self(bytes.try_into().map_err(|_| InvalidIdentity)?))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn fingerprint(&self) -> Digest {
        Digest::hash(&self.0)
    }

    pub fn verify(&self, envelope: &Envelope, proof: &Signature) -> Result<(), InvalidIdentity> {
        self.verify_message(&envelope.message()?, proof)
    }

    pub fn verify_canonical(
        &self,
        value: &impl Serialize,
        proof: &Signature,
    ) -> Result<(), InvalidIdentity> {
        self.verify_message(
            &serde_jcs::to_vec(value).map_err(|_| InvalidIdentity)?,
            proof,
        )
    }

    fn verify_message(&self, message: &[u8], proof: &Signature) -> Result<(), InvalidIdentity> {
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, self.0)
            .verify(message, &proof.0)
            .map_err(|_| InvalidIdentity)
    }
}

impl<'de> Deserialize<'de> for PublicKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = decode_secret::<65>(&text).map_err(serde::de::Error::custom)?;
        Self::from_sec1(&bytes).map_err(serde::de::Error::custom)
    }
}

impl Serialize for PublicKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&encode_secret(&self.0))
    }
}

pub struct Signature([u8; 64]);

impl Signature {
    pub fn parse(text: &str) -> Result<Self, InvalidIdentity> {
        Ok(Self(decode_secret(text)?))
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl<'de> Deserialize<'de> for Signature {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl Serialize for Signature {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&encode_secret(&self.0))
    }
}

/// The server reconstructs this closed object from the challenge and normalized request.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub v: u8,
    pub purpose: String,
    pub server_id: Uuid,
    pub incarnation: Uuid,
    pub origin: String,
    pub issuer_id: String,
    pub issuer_generation: String,
    pub challenge_id: Uuid,
    pub challenge_nonce: String,
    pub expires_at: String,
    pub method: String,
    pub project_id: Option<String>,
    pub command_id: Uuid,
    pub payload_sha256: Digest,
}

impl Envelope {
    pub fn message(&self) -> Result<Vec<u8>, InvalidIdentity> {
        serde_jcs::to_vec(self).map_err(|_| InvalidIdentity)
    }
}

#[cfg(test)]
#[path = "proof_tests.rs"]
mod tests;
