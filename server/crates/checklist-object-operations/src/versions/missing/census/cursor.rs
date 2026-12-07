use super::{Authority, Error, Seek};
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
                "checklist-managed-census-v2",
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

pub(super) fn read(
    scope: &Scope,
    key: &[u8; 32],
    token: Option<&str>,
) -> Result<Option<Seek>, Error> {
    let Some(token) = token else { return Ok(None) };
    let invalid = || Error::Rule("CURSOR_RESET");
    let mut wire = URL_SAFE_NO_PAD.decode(token).map_err(|_| invalid())?;
    if wire.len() < 12 + 16 {
        return Err(invalid());
    }
    let (nonce, data) = wire.split_at_mut(12);
    let cipher = cipher(key).map_err(|_| invalid())?;
    let clear = cipher
        .open_in_place(
            Nonce::try_assume_unique_for_key(nonce).map_err(|_| invalid())?,
            Aad::from(&scope.0),
            data,
        )
        .map_err(|_| invalid())?;
    let (issued_at, seek): (i64, Seek) = serde_json::from_slice(clear).map_err(|_| invalid())?;
    let age = OffsetDateTime::now_utc()
        .unix_timestamp()
        .saturating_sub(issued_at);
    if !(0..=86400).contains(&age) || seek.id.len() > 512 {
        return Err(invalid());
    }
    Ok(Some(seek))
}

pub(super) fn write(scope: &Scope, key: &[u8; 32], seek: Seek) -> Result<String, Error> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Error::Conflict)?;
    let mut data = serde_json::to_vec(&(OffsetDateTime::now_utc().unix_timestamp(), seek))
        .expect("serializable cursor position");
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&scope.0),
            &mut data,
        )
        .map_err(|_| Error::Conflict)?;
    let mut wire = Vec::from(nonce);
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
        let seek = Seek {
            id: "attachment-100".into(),
            ..Seek::default()
        };
        let token = write(&scope, &key, seek.clone()).unwrap();
        assert_eq!(read(&scope, &key, Some(&token)).unwrap(), Some(seek));
        auth.grant_generation += 1;
        for change in [
            Scope::new("project", &auth, "issuer", 100, false),
            Scope::new("different", &auth, "issuer", 200, true),
        ] {
            assert!(matches!(
                read(&change, &key, Some(&token)),
                Err(Error::Rule("CURSOR_RESET"))
            ));
        }
        assert!(read(&scope, &[5; 32], Some(&token)).is_err());
    }
}
