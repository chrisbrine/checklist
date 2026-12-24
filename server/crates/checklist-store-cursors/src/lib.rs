//! Authenticated page cursors shared by bounded PostgreSQL projections.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_store_core::Error;
use ring::{
    aead, hmac,
    rand::{SecureRandom, SystemRandom},
};

pub fn seal_page(offset: i64, binding: &str, now: i64, key: &[u8]) -> Result<String, Error> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Error::Conflict)?;
    seal(offset, binding, now, key, nonce)
}

fn stable_nonce(
    key: &[u8],
    domain: &[u8],
    bucket: i64,
    binding: &str,
    parts: &[&[u8]],
) -> Result<[u8; 12], Error> {
    let prf = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut input = hmac::Context::with_key(&prf);
    input.update(domain);
    input.update(&bucket.to_be_bytes());
    input.update(binding.as_bytes());
    for part in parts {
        input.update(part);
    }
    input.sign().as_ref()[..12]
        .try_into()
        .map_err(|_| Error::Conflict)
}

/// Identical browser pages in one validator window carry identical cursors.
pub fn seal_stable_page(
    offset: i64,
    binding: &str,
    bucket: i64,
    key: &[u8],
) -> Result<String, Error> {
    let offset_bytes = offset.to_be_bytes();
    let nonce = stable_nonce(
        key,
        b"checklist:stable-page-nonce:v1",
        bucket,
        binding,
        &[&offset_bytes],
    )?;
    seal(offset, binding, bucket, key, nonce)
}

fn seal(
    offset: i64,
    binding: &str,
    now: i64,
    key: &[u8],
    nonce: [u8; 12],
) -> Result<String, Error> {
    let cipher = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| Error::Conflict)?,
    );
    let mut data = [offset.to_be_bytes(), now.to_be_bytes()].concat();
    cipher
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(binding),
            &mut data,
        )
        .map_err(|_| Error::Conflict)?;
    Ok(URL_SAFE_NO_PAD.encode([nonce.as_slice(), &data].concat()))
}

const MAX_PAYLOAD_BYTES: usize = 2048;
const MAX_PAYLOAD_TOKEN: usize = 4096;

pub fn seal_payload(payload: &[u8], binding: &str, now: i64, key: &[u8]) -> Result<String, Error> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Error::Conflict)?;
    seal_bytes(payload, binding, now, key, nonce)
}

/// Deterministic authenticated keyset cursor for cacheable browser pages.
pub fn seal_stable_payload(
    payload: &[u8],
    binding: &str,
    bucket: i64,
    key: &[u8],
) -> Result<String, Error> {
    let nonce = stable_nonce(
        key,
        b"checklist:stable-payload-nonce:v1",
        bucket,
        binding,
        &[&[0], payload],
    )?;
    seal_bytes(payload, binding, bucket, key, nonce)
}

fn seal_bytes(
    payload: &[u8],
    binding: &str,
    now: i64,
    key: &[u8],
    nonce: [u8; 12],
) -> Result<String, Error> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(Error::Conflict);
    }
    let cipher = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| Error::Conflict)?,
    );
    let aad = format!("keyset:{binding}");
    let mut data = Vec::with_capacity(8 + payload.len() + 16);
    data.extend_from_slice(&now.to_be_bytes());
    data.extend_from_slice(payload);
    cipher
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad.as_bytes()),
            &mut data,
        )
        .map_err(|_| Error::Conflict)?;
    let mut wire = Vec::with_capacity(12 + data.len());
    wire.extend_from_slice(&nonce);
    wire.extend_from_slice(&data);
    Ok(URL_SAFE_NO_PAD.encode(wire))
}

pub fn open_payload(token: &str, binding: &str, now: i64, key: &[u8]) -> Result<Vec<u8>, Error> {
    if token.is_empty() || token.len() > MAX_PAYLOAD_TOKEN {
        return Err(Error::CursorReset);
    }
    let mut wire = URL_SAFE_NO_PAD
        .decode(token)
        .map_err(|_| Error::CursorReset)?;
    if wire.len() < 12 + 8 + 16 {
        return Err(Error::CursorReset);
    }
    let (nonce, data) = wire.split_at_mut(12);
    let cipher = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| Error::CursorReset)?,
    );
    let aad = format!("keyset:{binding}");
    let clear = cipher
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::CursorReset)?,
            aead::Aad::from(aad.as_bytes()),
            data,
        )
        .map_err(|_| Error::CursorReset)?;
    let (at, payload) = clear.split_at(8);
    let at = i64::from_be_bytes(at.try_into().map_err(|_| Error::CursorReset)?);
    if !(0..=86400).contains(&now.saturating_sub(at)) {
        return Err(Error::CursorReset);
    }
    Ok(payload.to_vec())
}

pub fn open_page(token: &str, binding: &str, now: i64, key: &[u8]) -> Result<i64, Error> {
    if token.len() != 59 {
        return Err(Error::CursorReset);
    }
    let mut wire = URL_SAFE_NO_PAD
        .decode(token)
        .map_err(|_| Error::CursorReset)?;
    let (nonce, data) = wire.split_at_mut(12);
    let cipher = aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| Error::CursorReset)?,
    );
    let clear = cipher
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::CursorReset)?,
            aead::Aad::from(binding),
            data,
        )
        .map_err(|_| Error::CursorReset)?;
    let (offset, at) = clear.split_at(8);
    let offset = i64::from_be_bytes(offset.try_into().map_err(|_| Error::CursorReset)?);
    let at = i64::from_be_bytes(at.try_into().map_err(|_| Error::CursorReset)?);
    if offset < 0 || !(0..=86400).contains(&now.saturating_sub(at)) {
        return Err(Error::CursorReset);
    }
    Ok(offset)
}

#[cfg(test)]
mod tests;
