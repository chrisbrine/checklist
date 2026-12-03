use crate::Error;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_domain::identity::Digest;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

pub(super) type SortKey = (i32, String, String);
const PREFIX: &str = "oi1.";
const MAX_AGE: i64 = 24 * 60 * 60;
const NONCE_BYTES: usize = 12;

pub struct WorkspaceCursorKey {
    version: u32,
    cipher: aead::LessSafeKey,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Boundary {
    pub(super) after: SortKey,
    pub(super) snapshot: String,
    issued_at: i64,
}

impl WorkspaceCursorKey {
    pub fn new(version: u32, bytes: &[u8; 32]) -> Self {
        let cipher = aead::LessSafeKey::new(
            aead::UnboundKey::new(&aead::AES_256_GCM, bytes).expect("AES-256 key length"),
        );
        Self { version, cipher }
    }

    pub(super) fn scope(
        &self,
        binding: &Value,
        status: &str,
        limit: usize,
    ) -> Result<Digest, Error> {
        Ok(Digest::canonical(&(
            "owner-inbox:v2",
            self.version,
            binding,
            status,
            limit,
        ))?)
    }

    pub(super) fn seal(
        &self,
        scope: &Digest,
        after: SortKey,
        snapshot: String,
    ) -> Result<String, Error> {
        let mut nonce = [0; NONCE_BYTES];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| Error::Conflict)?;
        let boundary = Boundary {
            after,
            snapshot,
            issued_at: OffsetDateTime::now_utc().unix_timestamp(),
        };
        let mut data = serde_json::to_vec(&boundary).map_err(|_| Error::Conflict)?;
        self.cipher
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(scope.as_bytes()),
                &mut data,
            )
            .map_err(|_| Error::Conflict)?;
        Ok(format!(
            "{PREFIX}{}",
            URL_SAFE_NO_PAD.encode([nonce.as_slice(), &data].concat())
        ))
    }

    pub(super) fn open(&self, scope: &Digest, token: &str) -> Result<Boundary, Error> {
        let token = token
            .strip_prefix(PREFIX)
            .filter(|token| token.len() <= 4096)
            .ok_or(Error::CursorReset)?;
        let mut wire = URL_SAFE_NO_PAD
            .decode(token)
            .map_err(|_| Error::CursorReset)?;
        let (nonce, data) = wire
            .split_at_mut_checked(NONCE_BYTES)
            .ok_or(Error::CursorReset)?;
        let clear = self
            .cipher
            .open_in_place(
                aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| Error::CursorReset)?,
                aead::Aad::from(scope.as_bytes()),
                data,
            )
            .map_err(|_| Error::CursorReset)?;
        let boundary: Boundary = serde_json::from_slice(clear).map_err(|_| Error::CursorReset)?;
        let now = OffsetDateTime::now_utc().unix_timestamp();
        if !(0..=MAX_AGE).contains(&now.saturating_sub(boundary.issued_at)) {
            return Err(Error::CursorReset);
        }
        Ok(boundary)
    }
}
