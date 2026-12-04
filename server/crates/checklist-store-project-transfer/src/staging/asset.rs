use super::*;
use sqlx::PgConnection;

const MAX_ICON_BYTES: usize = 5 * 1024 * 1024;

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub struct StagedIcon {
    id: Uuid,
    version: i64,
    revision: i64,
    upload_revision: i64,
    sha256: String,
    bucket: String,
    key: String,
    size: i64,
}

impl StagedIcon {
    pub fn object(&self) -> (Uuid, i64, &str) {
        (self.id, self.version, &self.sha256)
    }

    /// The operation holds its project and credential fences before this check.
    pub async fn recheck(
        &self,
        db: &mut PgConnection,
        authority: (Caller<'_>, Scope<'_>),
        incarnation: Uuid,
        upload: Uuid,
    ) -> Result<(), Error> {
        // Upload publication takes the object lock before moving upload state.
        sqlx::query("SELECT 1 FROM checklist.objects WHERE id=$1 FOR SHARE")
            .bind(self.id)
            .execute(&mut *db)
            .await?;
        sqlx::query("SELECT 1 FROM checklist.uploads WHERE id=$1 FOR SHARE")
            .bind(upload)
            .execute(&mut *db)
            .await?;
        let latest = load_icon(db, authority, incarnation, upload).await?;
        if latest != *self {
            return Err(Error::Conflict);
        }
        Ok(())
    }
}

impl ObjectStageReader {
    pub async fn load_icon(
        &self,
        authority: (Caller<'_>, Scope<'_>),
        upload: Uuid,
    ) -> Result<(StagedIcon, Vec<u8>), Error> {
        let (caller, scope) = authority;
        let project = scope.project().ok_or(Error::Unauthorized)?;
        let (mut db, current) = self.store.begin(Lane::Snapshot).await?;
        check_caller(&mut db, current.authority_epoch, caller, scope).await?;
        let asset = load_icon(
            &mut db,
            authority,
            self.store.identity().incarnation,
            upload,
        )
        .await?;
        db.commit().await?;
        let bytes = self
            .read_exact(
                (project, "project_icon"),
                (&asset.bucket, &asset.key, asset.size, &asset.sha256),
                MAX_ICON_BYTES,
            )
            .await?;
        Ok((asset, bytes))
    }
}

async fn load_icon(
    db: &mut PgConnection,
    authority: (Caller<'_>, Scope<'_>),
    incarnation: Uuid,
    upload: Uuid,
) -> Result<StagedIcon, Error> {
    let (
        Caller::Issuer {
            principal,
            id,
            kind: IssuerKind::OwnerDevice | IssuerKind::AgentSession,
            generation,
            authority_epoch,
        },
        Scope::Project {
            id: project,
            grant_generation,
        },
    ) = authority
    else {
        return Err(Error::Unauthorized);
    };
    sqlx::query_as(
        "SELECT o.id,o.object_version::bigint AS version,o.revision::bigint,
                u.revision::bigint AS upload_revision,encode(o.sha256,'hex') AS sha256,
                o.bucket,o.object_key AS key,o.size::bigint
         FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
         WHERE u.id=$1 AND o.project_id=$2 AND o.ticket_id IS NULL AND o.kind='project_icon'
           AND o.bucket_role='managed' AND o.state='available' AND u.state='published'
           AND u.expires_at > statement_timestamp() AND u.issuer_id=$3 AND u.principal=$4
           AND u.issuer_generation=$5 AND u.authority_epoch=$6 AND u.grant_generation=$7
           AND u.incarnation=$8 AND u.capability='project_icon_import'
           AND u.commit_command_id IS NOT NULL AND u.previous_object_id IS NULL
           AND u.staging_version IS NULL AND o.provider_version IS NULL
           AND o.size > 0 AND o.size <= $9
           AND NOT EXISTS(SELECT FROM checklist.object_removal_intents r
             WHERE r.object_id=o.id AND r.state IN ('copying','verified','admitted'))
           AND EXISTS(SELECT FROM checklist.object_references r
             WHERE r.object_id=o.id AND r.project_id=o.project_id AND r.active
               AND r.ref_kind='object_series' AND r.representation='current')",
    )
    .bind(upload)
    .bind(project)
    .bind(id)
    .bind(principal)
    .bind(generation)
    .bind(authority_epoch)
    .bind(grant_generation)
    .bind(incarnation)
    .bind(MAX_ICON_BYTES as i64)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)
}
