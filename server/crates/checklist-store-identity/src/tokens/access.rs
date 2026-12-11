use crate::pairing::current_key;
use checklist_domain::identity::KeyPurpose;
use checklist_store_core::Lane;

use super::*;

impl CredentialsStore {
    pub async fn authenticate(
        &self,
        access: &str,
        audience: Audience,
    ) -> Result<CredentialIdentity, AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Read).await?;
        let subject = self
            .check_access(&mut tx, access, audience, installation.authority_epoch)
            .await?;
        tx.commit().await?;
        Ok(subject)
    }

    pub async fn check_access(
        &self,
        db: &mut PgConnection,
        access: &str,
        audience: Audience,
        epoch: i64,
    ) -> Result<CredentialIdentity, AuthError> {
        if audience == Audience::Browser {
            return Err(Error::Unauthorized.into());
        }
        Ok(self.verified_access(db, access, audience, epoch).await?.0)
    }

    pub async fn check_browser_credential(
        &self,
        db: &mut PgConnection,
        access: &str,
        epoch: i64,
    ) -> Result<(CredentialIdentity, uuid::Uuid), AuthError> {
        self.verified_access(db, access, Audience::Browser, epoch)
            .await
    }

    pub async fn browser_access_millis(
        &self,
        db: &mut PgConnection,
        access: &str,
    ) -> Result<u64, AuthError> {
        let token = Presented::parse(access, TokenKind::Access)?;
        if token.audience != Audience::Browser {
            return Err(Error::Unauthorized.into());
        }
        let millis: i64 = sqlx::query_scalar(
            "SELECT floor(extract(epoch FROM (LEAST(expires_at,absolute_expires_at)
                 - clock_timestamp()))*1000)::bigint
             FROM checklist.auth_tokens WHERE id=$1 AND NOT (used_at IS NOT NULL OR revoked_at IS NOT NULL)",
        )
        .bind(token.id)
        .fetch_optional(db)
        .await?
        .filter(|millis| *millis > 0)
        .ok_or(AuthError::Unauthenticated)?;
        u64::try_from(millis).map_err(|_| AuthError::Unauthenticated)
    }

    async fn verified_access(
        &self,
        db: &mut PgConnection,
        access: &str,
        audience: Audience,
        epoch: i64,
    ) -> Result<(CredentialIdentity, uuid::Uuid), AuthError> {
        let token = Presented::parse(access, TokenKind::Access)?;
        let subject = self.verify_unexpired(db, &token, epoch).await?;
        if subject.0.audience != audience {
            return Err(Error::Unauthorized.into());
        }
        Ok(subject)
    }

    pub async fn inspect_bearer(
        &self,
        db: &mut PgConnection,
        wire: &str,
        epoch: i64,
    ) -> Result<Audience, AuthError> {
        let kind = if wire.split('.').nth(1) == Some("refresh") {
            TokenKind::Refresh
        } else {
            TokenKind::Access
        };
        let token = Presented::parse(wire, kind)?;
        Ok(self.verify_unexpired(db, &token, epoch).await?.0.audience)
    }

    async fn verify_unexpired(
        &self,
        db: &mut PgConnection,
        token: &Presented,
        epoch: i64,
    ) -> Result<(CredentialIdentity, uuid::Uuid), AuthError> {
        let (first, issuer) = self.token_issuer(db, token).await?;
        if token.audience == Audience::Agent {
            crate::broker::verify_broker_session(db, &first.issuer_id, issuer.generation, None)
                .await
                .map_err(AuthError::credential)?;
        }
        self.lock_family(db, first.family_id, &first.issuer_id, epoch, false)
            .await?;
        let current = self.lookup_token(db, token).await?;
        if !current.unexpired || current.used_at.is_some() || current.revoked_at.is_some() {
            return Err(AuthError::Unauthenticated);
        }
        if token.audience == Audience::Browser {
            browser_key(db, &first.issuer_id, &issuer).await?;
        }
        Ok((
            CredentialIdentity {
                audience: token.audience,
                id: first.issuer_id,
                principal: issuer.principal,
                generation: issuer.generation,
                epoch,
            },
            first.family_id,
        ))
    }
}

pub(super) async fn browser_key(
    db: &mut PgConnection,
    id: &str,
    issuer: &crate::pairing::LiveIssuer,
) -> Result<(), AuthError> {
    if issuer.principal != id || !checklist_domain::identity::browser_issuer_valid(id) {
        return Err(AuthError::Unauthenticated);
    }
    current_key(db, id, issuer.generation, KeyPurpose::BrowserGatewaySigning)
        .await
        .map_err(AuthError::credential)?;
    Ok(())
}
