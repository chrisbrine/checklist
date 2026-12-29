use crate::browser::BrowserPeer;
use crate::pairing::current_key;
use checklist_domain::identity::{KeyPurpose, PublicKey};
use checklist_store_core::Lane;

use super::*;

type VerifiedRow = (String, Uuid, String, i64, Vec<u8>, i32);

impl CredentialsStore {
    pub async fn authenticate(
        &self,
        access: &str,
        audience: Audience,
    ) -> Result<CredentialIdentity, AuthError> {
        let (mut tx, state) = self.primary.begin(Lane::Read).await?;
        let subject = self
            .check_access(&mut tx, access, audience, state.authority_epoch)
            .await?;
        tx.commit().await?;
        Ok(subject)
    }

    pub fn check_access<'a>(
        &'a self,
        db: &'a mut PgConnection,
        access: &'a str,
        audience: Audience,
        epoch: i64,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<CredentialIdentity, AuthError>> + Send + 'a>,
    > {
        if audience == Audience::Browser {
            return Box::pin(std::future::ready(Err(Error::Unauthorized.into())));
        }
        if audience == Audience::Owner && checklist_store_core::is_browser_owner_token(access) {
            return Box::pin(self.check_browser_as_owner(db, access, epoch));
        }
        Box::pin(async move { Ok(self.verify_access(db, access, audience, epoch, None).await?.0) })
    }

    async fn check_browser_as_owner(
        &self,
        db: &mut PgConnection,
        access: &str,
        epoch: i64,
    ) -> Result<CredentialIdentity, AuthError> {
        let verified = checklist_store_core::current_browser_owner().ok_or(Error::Unauthorized)?;
        let peer = BrowserPeer::from_verified(&verified);
        let reader = self.check_browser_owner_session(db, access, &peer, epoch).await?;
        let principal: String = sqlx::query_scalar(
            "SELECT principal::text FROM checklist.identity_owner_state WHERE initialized FOR SHARE",
        )
        .fetch_optional(db)
        .await?
        .ok_or(Error::Unauthorized)?;
        Ok(CredentialIdentity {
            audience: Audience::Owner,
            id: reader.id,
            principal,
            generation: reader.generation,
            epoch: reader.epoch,
        })
    }

    pub async fn check_browser_session(
        &self,
        db: &mut PgConnection,
        access: &str,
        peer: BrowserPeer<'_>,
        epoch: i64,
    ) -> Result<(CredentialIdentity, Uuid, u64), AuthError> {
        self.verify_access(db, access, Audience::Browser, epoch, Some((&peer, true))).await
    }

    pub(crate) async fn check_browser_owner_session(
        &self,
        db: &mut PgConnection,
        access: &str,
        peer: &BrowserPeer<'_>,
        epoch: i64,
    ) -> Result<CredentialIdentity, AuthError> {
        Ok(self.verify_access(db, access, Audience::Browser, epoch, Some((peer, false))).await?.0)
    }

    pub async fn browser_access_millis(&self, db: &mut PgConnection, access: &str) -> Result<u64, AuthError> {
        let token = Presented::parse(access, TokenKind::Access)?;
        if token.audience != Audience::Browser {
            return Err(Error::Unauthorized.into());
        }
        let millis: i64 = sqlx::query_scalar(include_str!("browser_millis.sql"))
            .bind(token.id)
            .fetch_optional(db)
            .await?
            .filter(|millis| *millis > 0)
            .ok_or(AuthError::Unauthenticated)?;
        u64::try_from(millis).map_err(|_| AuthError::Unauthenticated)
    }

    async fn verify_access(
        &self,
        db: &mut PgConnection,
        access: &str,
        audience: Audience,
        epoch: i64,
        peer: Option<(&BrowserPeer<'_>, bool)>,
    ) -> Result<(CredentialIdentity, Uuid, u64), AuthError> {
        let token = Presented::parse(access, TokenKind::Access)?;
        let subject = self.verify_unexpired(db, &token, epoch, peer).await?;
        (subject.0.audience == audience).then_some(subject).ok_or_else(|| Error::Unauthorized.into())
    }

    pub async fn inspect_bearer(&self, db: &mut PgConnection, wire: &str, epoch: i64) -> Result<Audience, AuthError> {
        let kind = if wire.split('.').nth(1) == Some("refresh") {
            TokenKind::Refresh
        } else {
            TokenKind::Access
        };
        Ok(self.verify_unexpired(db, &Presented::parse(wire, kind)?, epoch, None).await?.0.audience)
    }

    async fn verify_unexpired(
        &self,
        db: &mut PgConnection,
        token: &Presented,
        epoch: i64,
        peer: Option<(&BrowserPeer<'_>, bool)>,
    ) -> Result<(CredentialIdentity, Uuid, u64), AuthError> {
        let sql = match token.audience {
            Audience::Agent => include_str!("verify_agent.sql"),
            _ => include_str!("verify_token.sql"),
        };
        let (id, family, principal, generation, verifier, version) =
            sqlx::query_as::<_, VerifiedRow>(sql)
                .bind(token.id)
                .bind(token.audience.issuer_kind())
                .bind(token.audience.as_str())
                .bind(token.kind.as_str())
                .bind(self.primary.identity().incarnation)
                .bind(epoch)
                .fetch_optional(&mut *db)
                .await?
                .ok_or(AuthError::Unauthenticated)?;
        let (purpose, secret) = (token.purpose(), &token.secret);
        self.check_verifier(&purpose, token.id, secret, version, &verifier)
            .map_err(AuthError::credential)?;
        let (current, millis): (bool, Option<i64>) = sqlx::query_as(include_str!("token_current.sql"))
            .bind(token.id)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(AuthError::Unauthenticated)?;
        if !current {
            return Err(AuthError::Unauthenticated);
        }
        let remaining_millis = millis.and_then(|value| u64::try_from(value).ok()).unwrap_or(0);
        if token.audience == Audience::Browser {
            verify_browser_reader(db, &id, &principal, generation, peer).await?;
        }
        let identity = CredentialIdentity { audience: token.audience, id, principal, generation, epoch };
        Ok((identity, family, remaining_millis))
    }
}

pub(super) async fn verify_browser_reader(
    db: &mut PgConnection,
    id: &str,
    principal: &str,
    generation: i64,
    peer: Option<(&BrowserPeer<'_>, bool)>,
) -> Result<(), AuthError> {
    if principal != id || !checklist_domain::identity::browser_issuer_valid(id) {
        return Err(AuthError::Unauthenticated);
    }
    let Some((peer, as_unauthenticated)) = peer else {
        return browser_key(db, id, generation).await;
    };
    let row: Option<(Vec<u8>, bool)> = sqlx::query_as(
        "SELECT k.public_key, (r.issuer_id IS NOT NULL) FROM checklist.issuer_keys k
         LEFT JOIN checklist.identity_browser_readers r
           ON r.issuer_id = k.issuer_id AND r.login = $4 AND r.web_origin = $5
         WHERE k.issuer_id = $1 AND k.generation = $2 AND k.purpose = $3 AND k.revoked_at IS NULL
         FOR SHARE OF k",
    )
    .bind(id).bind(generation).bind(KeyPurpose::BrowserGatewaySigning.as_str())
    .bind(peer.login).bind(peer.origin)
    .fetch_optional(db)
    .await?;
    let (key, matched) = row.ok_or(AuthError::Unauthenticated)?;
    PublicKey::from_sec1(&key).map_err(|_| AuthError::Store(Error::Conflict))?;
    peer.validate().map_err(|e| browser_peer_error(as_unauthenticated, e))?;
    matched
        .then_some(())
        .ok_or_else(|| browser_peer_error(as_unauthenticated, Error::Unauthorized))
}

fn browser_peer_error(as_unauthenticated: bool, error: Error) -> AuthError {
    if as_unauthenticated {
        AuthError::credential(error)
    } else {
        error.into()
    }
}

async fn browser_key(db: &mut PgConnection, id: &str, generation: i64) -> Result<(), AuthError> {
    current_key(db, id, generation, KeyPurpose::BrowserGatewaySigning)
        .await
        .map_err(AuthError::credential)?;
    Ok(())
}
