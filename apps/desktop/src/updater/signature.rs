use anyhow::{Context, Result, ensure};
use checklist_domain::identity::Digest;
use ring::signature::{ED25519, UnparsedPublicKey};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::BTreeMap;

pub const LIMIT: usize = 65_536;
pub type Pins = BTreeMap<String, String>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Signature {
    key_id: String,
    fingerprint: String,
    signature: String,
}

pub fn canonical<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    ensure!(
        bytes.len() <= LIMIT && bytes.is_ascii(),
        "bad metadata size or encoding"
    );
    let mut value: Value = serde_json::from_slice(bytes)?;
    ensure!(value.is_object(), "expected an object");
    value.sort_all_objects();
    let mut encoded = serde_json::to_vec(&value)?;
    encoded.push(b'\n');
    // Comparing to the original bytes also rejects duplicate keys and trailing data.
    ensure!(bytes == encoded, "noncanonical metadata");
    Ok(serde_json::from_value(value)?)
}

pub fn hex<const N: usize>(input: &str) -> Result<[u8; N]> {
    ensure!(
        input.len() == N * 2
            && input
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid hex"
    );
    let mut output = [0; N];
    for (i, byte) in output.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&input[i * 2..i * 2 + 2], 16)?;
    }
    Ok(output)
}

pub fn verify(payload: &[u8], detached: &[u8], pins: &Pins, id: &str) -> Result<()> {
    let sig: Signature = canonical(detached)?;
    ensure!(
        (1..=64).contains(&id.len()) && id.as_bytes()[0].is_ascii_alphanumeric(),
        "bad key ID"
    );
    ensure!(
        id.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
        "bad key ID"
    );
    ensure!(id == sig.key_id, "signing key mismatch");
    let key = hex::<32>(pins.get(id).context("untrusted release key")?)?;
    ensure!(
        Digest::hash(&key).to_string() == sig.fingerprint,
        "key fingerprint mismatch"
    );
    let signature = hex::<64>(&sig.signature)?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(payload, &signature)
        .map_err(|_| anyhow::anyhow!("invalid Ed25519 signature"))
}
