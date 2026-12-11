mod challenge;

use self::challenge::{refresh_spec, refresh_token};
use super::*;
use crate::browser::BrowserPeer;
use crate::challenges::{ChallengeSpec, consume};
use crate::host_report::report_machine_host;
use crate::pairing::current_key;
use checklist_domain::identity::KeyPurpose;
use checklist_domain::identity::{Envelope, MachineHost};

impl CredentialsStore {
    pub async fn finish_refresh(
        &self,
        refresh: &str,
        request: RefreshFinish,
        host: Option<&MachineHost>,
    ) -> Result<Credentials, AuthError> {
        self.rotate_refresh(refresh, request, host, None).await
    }

    pub async fn browser_refresh_finish(
        &self,
        refresh: &str,
        request: RefreshFinish,
        peer: BrowserPeer<'_>,
    ) -> Result<Credentials, AuthError> {
        self.rotate_refresh(refresh, request, None, Some(peer))
            .await
    }

    async fn rotate_refresh(
        &self,
        refresh: &str,
        request: RefreshFinish,
        host: Option<&MachineHost>,
        peer: Option<BrowserPeer<'_>>,
    ) -> Result<Credentials, AuthError> {
        let token = refresh_token(refresh, peer.as_ref())?;
        if host.is_some() && token.audience != Audience::Machine {
            return Err(Error::Unauthorized.into());
        }
        let challenge::LockedRefresh {
            mut tx,
            epoch,
            row,
            binding,
        } = self.begin_refresh(&token, peer.as_ref()).await?;
        check_refresh_scope(&row, &request, binding.as_ref())?;
        let timestamp = now(&mut tx).await?;
        let spec = refresh_spec(&row, &token, epoch, binding.as_ref(), timestamp)?;
        let envelope = self
            .refresh_envelope(&mut tx, &spec, &request, peer.as_ref())
            .await?;
        verify_and_consume_refresh(
            &mut tx,
            token.audience,
            &row,
            binding.as_ref(),
            &envelope,
            &request,
        )
        .await?;
        let result = self
            .finish_rotation(&mut tx, &token, &row, timestamp, host)
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn finish_rotation(
        &self,
        db: &mut PgConnection,
        token: &Presented,
        row: &TokenRow,
        timestamp: OffsetDateTime,
        host: Option<&MachineHost>,
    ) -> Result<Credentials, AuthError> {
        rotate_refresh_tokens(db, token, row).await?;
        let result = self
            .issue_pair(
                db,
                Issue {
                    audience: token.audience,
                    issuer: &row.issuer_id,
                    generation: row.issuer_generation,
                    family: row.family_id,
                    now: timestamp,
                    absolute: row.absolute_expires_at,
                },
            )
            .await?;
        if let Some(host) = host {
            report_machine_host(db, &row.issuer_id, row.issuer_generation, host).await?;
        }
        Ok(result)
    }

    async fn refresh_envelope(
        &self,
        db: &mut PgConnection,
        spec: &ChallengeSpec<'_>,
        request: &RefreshFinish,
        peer: Option<&BrowserPeer<'_>>,
    ) -> Result<Envelope, AuthError> {
        let challenge = self
            .challenge_row(db, request.challenge_id, spec.epoch, Some(spec.issuer_id))
            .await?;
        check_refresh_session(db, request.challenge_id, peer).await?;
        Ok(self.bound_envelope(&challenge, request.challenge_id, spec, request.command_id)?)
    }
}

async fn check_refresh_session(
    db: &mut PgConnection,
    id: Uuid,
    peer: Option<&BrowserPeer<'_>>,
) -> Result<(), AuthError> {
    if let Some(peer) = peer {
        crate::browser::check_challenge_session(db, id, peer)
            .await
            .map_err(AuthError::credential)?;
    }
    Ok(())
}

async fn verify_and_consume_refresh(
    db: &mut PgConnection,
    audience: Audience,
    row: &TokenRow,
    binding: Option<&BrokerBinding>,
    envelope: &Envelope,
    request: &RefreshFinish,
) -> Result<(), Error> {
    let signature = &request.signature;
    match audience {
        Audience::Owner => {
            let signing = current_key(
                db,
                &row.issuer_id,
                row.issuer_generation,
                KeyPurpose::OwnerSigning,
            )
            .await?;
            if signing.verify(envelope, signature).is_err() {
                let transport = current_key(
                    db,
                    &row.issuer_id,
                    row.issuer_generation,
                    KeyPurpose::OwnerTransport,
                )
                .await?;
                transport
                    .verify(envelope, signature)
                    .map_err(|_| Error::Unauthorized)?;
            }
        }
        Audience::Machine => {
            verify_key(db, row, KeyPurpose::MachineAttestation, envelope, signature).await?
        }
        Audience::Browser => {
            verify_key(
                db,
                row,
                KeyPurpose::BrowserGatewaySigning,
                envelope,
                signature,
            )
            .await?
        }
        Audience::Agent => {
            let binding = binding.ok_or(Error::Unauthorized)?;
            crate::broker::verify_agent_refresh(db, &row.issuer_id, binding, envelope, signature)
                .await?;
        }
    }
    consume(db, request.challenge_id).await
}

async fn verify_key(
    db: &mut PgConnection,
    row: &TokenRow,
    purpose: KeyPurpose,
    envelope: &Envelope,
    signature: &Signature,
) -> Result<(), Error> {
    current_key(db, &row.issuer_id, row.issuer_generation, purpose)
        .await?
        .verify(envelope, signature)
        .map_err(|_| Error::Unauthorized)
}

async fn rotate_refresh_tokens(
    db: &mut PgConnection,
    token: &Presented,
    row: &TokenRow,
) -> Result<(), AuthError> {
    let consumed = sqlx::query!(
            "UPDATE checklist.auth_tokens SET used_at=clock_timestamp()
             WHERE id=$1 AND used_at IS NULL AND revoked_at IS NULL AND expires_at > clock_timestamp()",
            token.id,
        ).execute(&mut *db).await?.rows_affected();
    if consumed != 1 {
        return Err(AuthError::Unauthenticated);
    }
    sqlx::query!(
        "UPDATE checklist.auth_tokens SET revoked_at=clock_timestamp()
             WHERE family_id=$1 AND kind='access' AND revoked_at IS NULL",
        row.family_id,
    )
    .execute(&mut *db)
    .await?;
    Ok(())
}

fn check_refresh_scope(
    row: &TokenRow,
    request: &RefreshFinish,
    binding: Option<&BrokerBinding>,
) -> Result<(), AuthError> {
    if !row.unexpired || row.revoked_at.is_some() {
        return Err(AuthError::Unauthenticated);
    }
    if request.binding.as_ref() != binding {
        return Err(Error::Unauthorized.into());
    }
    Ok(())
}
