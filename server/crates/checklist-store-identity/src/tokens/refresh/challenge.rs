use super::*;
use crate::Challenge;
use crate::challenges::TOKEN_REFRESH;
use checklist_domain::identity::Digest;
use checklist_store_core::Lane;
use serde_json::json;
use sqlx::{Postgres, Transaction};

const REFRESH_METHOD: &str = "POST /v1/auth/token/refresh";

pub(super) struct LockedRefresh<'a> {
    pub(super) tx: Transaction<'a, Postgres>,
    pub(super) epoch: i64,
    pub(super) row: TokenRow,
    pub(super) binding: Option<BrokerBinding>,
}

impl CredentialsStore {
    pub async fn refresh_challenge(&self, refresh: &str) -> Result<Challenge, AuthError> {
        self.issue_refresh_challenge(refresh, None).await
    }

    pub async fn browser_refresh_challenge(
        &self,
        refresh: &str,
        peer: BrowserPeer<'_>,
    ) -> Result<Challenge, AuthError> {
        self.issue_refresh_challenge(refresh, Some(peer)).await
    }

    async fn issue_refresh_challenge(
        &self,
        refresh: &str,
        peer: Option<BrowserPeer<'_>>,
    ) -> Result<Challenge, AuthError> {
        let token = refresh_token(refresh, peer.as_ref())?;
        let LockedRefresh {
            mut tx,
            epoch,
            row,
            binding,
        } = self.begin_refresh(&token, peer.as_ref()).await?;
        if !row.unexpired || row.revoked_at.is_some() {
            return Err(AuthError::Unauthenticated);
        }
        let spec = refresh_spec(&row, &token, epoch, binding.as_ref(), now(&mut tx).await?)?;
        let challenge = match peer.as_ref() {
            Some(peer) => self.new_browser_challenge(&mut tx, spec, peer).await?,
            None => self.new_challenge(&mut tx, spec).await?,
        };
        tx.commit().await?;
        Ok(challenge)
    }

    pub(super) async fn begin_refresh(
        &self,
        token: &Presented,
        peer: Option<&BrowserPeer<'_>>,
    ) -> Result<LockedRefresh<'_>, AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let (row, binding) = self.lock_refresh(&mut tx, token, epoch, peer).await?;
        let tx = reject_reused_refresh(tx, &row).await?;
        Ok(LockedRefresh {
            tx,
            epoch,
            row,
            binding,
        })
    }

    async fn lock_refresh(
        &self,
        db: &mut PgConnection,
        token: &Presented,
        epoch: i64,
        peer: Option<&BrowserPeer<'_>>,
    ) -> Result<(TokenRow, Option<BrokerBinding>), AuthError> {
        let (first, issuer) = self.token_issuer(db, token).await?;
        if let Some(peer) = peer {
            peer.check(db, &first.issuer_id)
                .await
                .map_err(AuthError::credential)?;
            let (id, p, g) = (&first.issuer_id, &issuer.principal, issuer.generation);
            crate::tokens::access::browser_key(db, id, p, g).await?;
        }
        let binding = if token.audience == Audience::Agent {
            Some(
                crate::broker::verify_broker_session(db, &first.issuer_id, issuer.generation, None)
                    .await
                    .map_err(AuthError::credential)?,
            )
        } else {
            None
        };
        self.lock_family(db, first.family_id, &first.issuer_id, epoch, true)
            .await?;
        Ok((self.lookup_token(db, token).await?, binding))
    }
}

pub(super) fn refresh_spec<'a>(
    row: &'a TokenRow,
    token: &Presented,
    epoch: i64,
    binding: Option<&BrokerBinding>,
    now: OffsetDateTime,
) -> Result<ChallengeSpec<'a>, Error> {
    let payload = json!({
        "audience": token.audience, "family_id": row.family_id, "refresh_id": token.id,
        "attested_binding": binding,
    });
    let method = if token.audience == Audience::Browser {
        "POST /v1/auth/browser/token/refresh"
    } else {
        REFRESH_METHOD
    };
    Ok(ChallengeSpec {
        epoch,
        issuer_id: &row.issuer_id,
        issuer_exists: true,
        generation: row.issuer_generation,
        purpose: TOKEN_REFRESH,
        method,
        project: None,
        grant_generation: None,
        command_id: None,
        digest: Digest::canonical(&payload)?,
        enrollment: None,
        expires: (now
            + Duration::seconds(if token.audience == Audience::Agent {
                60
            } else {
                120
            }))
        .min(row.absolute_expires_at),
    })
}

pub(super) fn refresh_token(
    refresh: &str,
    peer: Option<&BrowserPeer<'_>>,
) -> Result<Presented, AuthError> {
    let token = Presented::parse(refresh, TokenKind::Refresh)?;
    if (token.audience == Audience::Browser) != peer.is_some() {
        return Err(Error::Unauthorized.into());
    }
    Ok(token)
}

async fn reject_reused_refresh<'a>(
    mut tx: sqlx::Transaction<'a, sqlx::Postgres>,
    row: &TokenRow,
) -> Result<sqlx::Transaction<'a, sqlx::Postgres>, AuthError> {
    if row.used_at.is_some() {
        fence_family(&mut tx, row.family_id).await?;
        tx.commit().await?;
        return Err(AuthError::Unauthenticated);
    }
    Ok(tx)
}
