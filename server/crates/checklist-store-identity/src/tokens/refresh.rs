use super::*;
use crate::host_report::report_machine_host;
use checklist_domain::identity::{Envelope, MachineHost};

impl CredentialsStore {
    pub async fn finish_refresh(
        &self,
        refresh: &str,
        request: RefreshFinish,
        host: Option<&MachineHost>,
    ) -> Result<Credentials, AuthError> {
        let token = Presented::parse(refresh, TokenKind::Refresh)?;
        if host.is_some() && token.audience != Audience::Machine {
            return Err(Error::Unauthorized.into());
        }
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let (row, binding) = self.lock_refresh(&mut tx, &token, epoch).await?;
        if row.used_at.is_some() {
            fence_family(&mut tx, row.family_id).await?;
            tx.commit().await?;
            return Err(AuthError::Unauthenticated);
        }
        check_refresh_scope(&row, &request, binding.as_ref())?;
        let timestamp = now(&mut tx).await?;
        let spec = refresh_spec(&row, &token, epoch, binding.as_ref(), timestamp)?;
        let challenge = self
            .challenge_row(&mut tx, request.challenge_id, epoch, Some(&row.issuer_id))
            .await?;
        let envelope =
            self.bound_envelope(&challenge, request.challenge_id, &spec, request.command_id)?;
        verify_refresh(
            &mut tx,
            token.audience,
            &row,
            binding.as_ref(),
            &envelope,
            &request.signature,
        )
        .await?;
        consume(&mut tx, request.challenge_id).await?;
        rotate_refresh_tokens(&mut tx, &token, &row).await?;
        let result = self
            .issue_pair(
                &mut tx,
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
            report_machine_host(&mut tx, &row.issuer_id, row.issuer_generation, host).await?;
        }
        tx.commit().await?;
        Ok(result)
    }
}

async fn verify_refresh(
    db: &mut PgConnection,
    audience: Audience,
    row: &TokenRow,
    binding: Option<&BrokerBinding>,
    envelope: &Envelope,
    signature: &Signature,
) -> Result<(), Error> {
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
            current_key(
                db,
                &row.issuer_id,
                row.issuer_generation,
                KeyPurpose::MachineAttestation,
            )
            .await?
            .verify(envelope, signature)
            .map_err(|_| Error::Unauthorized)?;
        }
        Audience::Agent => {
            let binding = binding.ok_or(Error::Unauthorized)?;
            crate::broker::verify_agent_refresh(db, &row.issuer_id, binding, envelope, signature)
                .await?;
        }
    }
    Ok(())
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
