use super::{Authority, Error};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use time::OffsetDateTime;

pub(super) struct Scope(Vec<u8>);

impl Scope {
    pub(super) fn new(
        project: &str,
        authority: &Authority,
        issuer: &str,
        limit: usize,
        global: bool,
    ) -> Self {
        Self(
            serde_json::to_vec(&(
                "checklist-managed-census-v1",
                project,
                &authority.principal,
                issuer,
                authority.issuer_generation,
                authority.grant_generation,
                authority.epoch,
                authority.incarnation,
                limit,
                global,
            ))
            .expect("serializable cursor authority"),
        )
    }
}

pub(super) struct Position {
    pub(super) offset: usize,
    pub(super) manifest: [u8; 32],
}

pub(super) fn read(
    scope: &Scope,
    key: Option<&[u8; 32]>,
    token: Option<&str>,
) -> Result<Option<Position>, Error> {
    let Some(token) = token else { return Ok(None) };
    let invalid = || Error::Rule("CURSOR_RESET");
    let key = key.ok_or_else(invalid)?;
    // nonce + offset + issued_at + SHA-256 + tag
    if token.len() != 102 {
        return Err(invalid());
    }
    let mut wire = URL_SAFE_NO_PAD.decode(token).map_err(|_| invalid())?;
    let (nonce, data) = wire.split_at_mut(12);
    let cipher = cipher(key).map_err(|_| invalid())?;
    let clear = cipher
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).map_err(|_| invalid())?,
            Aad::from(&scope.0),
            data,
        )
        .map_err(|_| invalid())?;
    let offset = u64::from_be_bytes(clear[..8].try_into().map_err(|_| invalid())?);
    let issued_at = i64::from_be_bytes(clear[8..16].try_into().map_err(|_| invalid())?);
    if !(0..=86400).contains(
        &OffsetDateTime::now_utc()
            .unix_timestamp()
            .saturating_sub(issued_at),
    ) {
        return Err(invalid());
    }
    Ok(Some(Position {
        offset: usize::try_from(offset).map_err(|_| invalid())?,
        manifest: clear[16..].try_into().map_err(|_| invalid())?,
    }))
}

pub(super) fn write(
    scope: &Scope,
    key: &[u8; 32],
    offset: usize,
    manifest: &[u8],
) -> Result<String, Error> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Error::Conflict)?;
    let issued_at = OffsetDateTime::now_utc().unix_timestamp();
    let mut wire = Vec::from(nonce);
    let mut data = [
        (offset as u64).to_be_bytes().as_slice(),
        issued_at.to_be_bytes().as_slice(),
        manifest,
    ]
    .concat();
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&scope.0),
            &mut data,
        )
        .map_err(|_| Error::Conflict)?;
    wire.extend(data);
    Ok(URL_SAFE_NO_PAD.encode(wire))
}

fn cipher(key: &[u8; 32]) -> Result<LessSafeKey, Error> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| Error::Conflict)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn missing_cursor_binds_observation_page_to_authority_and_scope() {
        let key = [4; 32];
        let mut auth = Authority {
            principal: "fixture".into(),
            issuer_generation: 1,
            grant_generation: 1,
            epoch: 1,
            incarnation: Uuid::new_v4(),
        };
        let scope = Scope::new("project", &auth, "issuer", 100, false);
        let token = write(&scope, &key, 100, &[7; 32]).unwrap();
        let page = read(&scope, Some(&key), Some(&token)).unwrap().unwrap();
        assert_eq!(page.offset, 100);
        assert_eq!(page.manifest, [7; 32]);
        auth.grant_generation += 1;
        for change in [
            Scope::new("project", &auth, "issuer", 100, false),
            Scope::new("different", &auth, "issuer", 200, true),
        ] {
            assert!(matches!(
                read(&change, Some(&key), Some(&token)),
                Err(Error::Rule("CURSOR_RESET"))
            ));
        }
        assert!(read(&scope, Some(&[5; 32]), Some(&token)).is_err());
    }
}
