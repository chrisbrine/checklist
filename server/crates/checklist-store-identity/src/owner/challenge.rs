use super::*;

pub struct OwnerChallenge<'a> {
    pub method: &'a str,
    pub project: Option<&'a str>,
    pub command: Uuid,
    pub digest: Digest,
}

impl CredentialsStore {
    pub async fn owner_challenge(
        &self,
        access: &str,
        request: OwnerChallenge<'_>,
    ) -> Result<Challenge, AuthError> {
        let OwnerChallenge {
            method,
            project,
            command,
            digest,
        } = request;
        if command.is_nil()
            || !checklist_domain::identity::identifier_valid(method)
            || method.len() > 256
        {
            return Err(Error::InvalidInput.into());
        }
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let subject = self
            .check_access(
                &mut tx,
                access,
                Audience::Owner,
                installation.authority_epoch,
            )
            .await?;
        let grant_generation = match project {
            Some(project) => Some(project_generation(&mut tx, &subject, project).await?),
            None => None,
        };
        current_key(
            &mut tx,
            &subject.id,
            subject.generation,
            KeyPurpose::OwnerSigning,
        )
        .await?;
        let spec = owner_spec(
            &subject,
            OwnerIntent {
                method,
                project,
                grant_generation,
                id: command,
                digest,
            },
            now(&mut tx).await?,
        );
        let challenge = self.new_challenge(&mut tx, spec).await?;
        tx.commit().await?;
        Ok(challenge)
    }
    pub(super) async fn owner_scope<'a>(
        &self,
        access: &str,
        project: Option<&'a str>,
    ) -> Result<(CredentialIdentity, Scope<'a>), AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Read).await?;
        let subject = self
            .check_access(
                &mut tx,
                access,
                Audience::Owner,
                installation.authority_epoch,
            )
            .await?;
        let scope = match project {
            Some(id) => Scope::Project {
                id,
                grant_generation: project_generation(&mut tx, &subject, id).await?,
            },
            None => Scope::Installation,
        };
        tx.commit().await?;
        Ok((subject, scope))
    }
}

pub(super) struct OwnerIntent<'a> {
    pub method: &'a str,
    pub project: Option<&'a str>,
    pub grant_generation: Option<i64>,
    pub id: Uuid,
    pub digest: Digest,
}

pub(super) fn owner_spec<'a>(
    subject: &'a CredentialIdentity,
    intent: OwnerIntent<'a>,
    now: time::OffsetDateTime,
) -> ChallengeSpec<'a> {
    let OwnerIntent {
        method,
        project,
        grant_generation,
        id,
        digest,
    } = intent;
    ChallengeSpec {
        epoch: subject.epoch,
        issuer_id: &subject.id,
        issuer_exists: true,
        generation: subject.generation,
        purpose: OWNER_COMMAND,
        method,
        project,
        grant_generation,
        command_id: Some(id),
        digest,
        enrollment: None,
        expires: now + Duration::seconds(120),
    }
}

pub async fn project_generation(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
) -> Result<i64, Error> {
    if subject.is_browser_owner() {
        return sqlx::query_scalar(
            "SELECT 1::bigint FROM checklist.projects WHERE id=$1 FOR SHARE",
        )
        .bind(project)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Unauthorized);
    }
    sqlx::query_scalar!(
        r#"SELECT generation::bigint AS "generation!" FROM checklist.project_grants
           WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL FOR SHARE"#,
        project,
        &subject.id,
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}
