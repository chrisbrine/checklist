use crate::pairing::current_key;
use checklist_domain::identity::KeyPurpose;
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
        Ok(self.verify_access(db, access, audience, epoch).await?.0)
    }

    pub async fn check_browser_credential(
        &self,
        db: &mut PgConnection,
        access: &str,
        epoch: i64,
    ) -> Result<(CredentialIdentity, uuid::Uuid), AuthError> {
        self.verify_access(db, access, Audience::Browser, epoch)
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
    ) -> Result<(CredentialIdentity, uuid::Uuid), AuthError> {
        let token = Presented::parse(access, TokenKind::Access)?;
        let subject = self.verify_unexpired(db, &token, epoch).await?;
        (subject.0.audience == audience)
            .then_some(subject)
            .ok_or_else(|| Error::Unauthorized.into())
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
        Ok(self
            .verify_unexpired(db, &Presented::parse(wire, kind)?, epoch)
            .await?
            .0
            .audience)
    }

    async fn verify_unexpired(
        &self,
        db: &mut PgConnection,
        token: &Presented,
        epoch: i64,
    ) -> Result<(CredentialIdentity, Uuid), AuthError> {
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
        sqlx::query_scalar::<_, bool>(include_str!("token_current.sql"))
            .bind(token.id)
            .fetch_optional(&mut *db)
            .await?
            .filter(|ok| *ok)
            .ok_or(AuthError::Unauthenticated)?;
        if token.audience == Audience::Browser {
            browser_key(db, &id, &principal, generation).await?;
        }
        let audience = token.audience;
        Ok((
            CredentialIdentity {
                audience,
                id,
                principal,
                generation,
                epoch,
            },
            family,
        ))
    }
}

pub(super) async fn browser_key(
    db: &mut PgConnection,
    id: &str,
    principal: &str,
    generation: i64,
) -> Result<(), AuthError> {
    if principal != id || !checklist_domain::identity::browser_issuer_valid(id) {
        return Err(AuthError::Unauthenticated);
    }
    current_key(db, id, generation, KeyPurpose::BrowserGatewaySigning)
        .await
        .map_err(AuthError::credential)?;
    Ok(())
}
