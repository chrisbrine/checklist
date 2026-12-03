//! Authenticated page cursors shared by bounded PostgreSQL projections.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_store_core::Error;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};

pub fn seal_page(offset: i64, binding: &str, now: i64, key: &[u8]) -> Result<String, Error> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Error::Conflict)?;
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
