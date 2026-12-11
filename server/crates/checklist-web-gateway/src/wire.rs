use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::rand::{SecureRandom, SystemRandom};
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::{Failure, Result};

pub(crate) fn canonical_id(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|id| !id.is_nil() && id.to_string() == value)
}

pub(crate) fn opaque(value: &str, bytes: usize) -> bool {
    let mut decoded = [0; 64];
    URL_SAFE_NO_PAD.decode_slice(value, &mut decoded) == Ok(bytes)
}

pub(crate) fn random<const N: usize>() -> Result<String> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Failure("secure random generator failed"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(crate) fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    checklist_domain::json_input::decode(bytes).map_err(|_| Failure("invalid protocol JSON"))
}
