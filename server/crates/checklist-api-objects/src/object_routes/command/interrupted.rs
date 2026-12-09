//! Recover staged bytes from an interrupted source upload.

use checklist_object_operations::{
    backend::{Locator, Maintenance},
    uploads::{Reserve, Upload, check_quota},
    versions::{Authority, Error, Issuer, Kind, hash_bytes, lock_series, lock_ticket},
};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

type Scope<'a> = (&'a str, &'a Issuer<'a>, &'a Authority);

#[derive(Clone, Eq, PartialEq)]
pub(super) struct InterruptedUpload {
    upload: Uuid,
    object: Uuid,
    series: Uuid,
    staging: Locator,
    expires_at: String,
    ticket_revision: Option<i64>,
}

impl InterruptedUpload {
    /// A trusted storage lookup runs after the authority and ticket locks are released.
    pub(super) async fn inspect(
        maintenance: &Maintenance,
        mut db: Transaction<'_, Postgres>,
        project: &str,
        issuer: &Issuer<'_>,
        args: &Reserve,
    ) -> Result<Option<Self>, Error> {
        let digest = hash_bytes(&args.sha256)?;
        let authority = issuer.lock(&mut db, project).await?;
        let revision = lock_ticket(&mut db, project, args.task_id.as_deref()).await?;
        let scope = (project, issuer, &authority);
        let Some(candidate) = candidate(&mut db, scope, args, &digest, None).await? else {
            return Ok(None);
        };
        match check_quota(&mut db, project, args.size).await {
            Err(Error::UploadQuota(..)) => (),
            Ok(()) => return Ok(None),
            Err(error) => return Err(error),
        }
        db.commit().await?;
        let presence = maintenance.present(&candidate.staging, false);
        Ok((matches!(
            tokio::time::timeout(Duration::from_secs(2), presence).await,
            Ok(Ok(true))
        ) && revision == candidate.ticket_revision)
            .then_some(candidate))
    }

    pub(super) async fn resolve(
        &self,
        db: &mut PgConnection,
        (project, issuer): (&str, &Issuer<'_>),
        args: &Reserve,
        quota: Error,
    ) -> Result<Value, Error> {
        // The first reservation attempt took the authority, ticket and quota locks.
        let authority = issuer.lock(db, project).await?;
        let scope = (project, issuer, &authority);
        if !self.same_candidate(db, scope, args).await? {
            return Err(quota);
        }
        let revision = lock_ticket(db, project, args.task_id.as_deref()).await?;
        if revision != self.ticket_revision {
            return Err(quota);
        }
        Ok(self.staged_receipt(args))
    }

    fn staged_receipt(&self, args: &Reserve) -> Value {
        let upload = Upload {
            upload_id: self.upload,
            object_id: self.object,
            object_series_id: self.series,
            object_version: 1,
            size: args.size,
            sha256: args.sha256.clone(),
            expires_at: self.expires_at.clone(),
            state: "reserved".into(),
        };
        let mut data = json!(upload);
        data["staged_recovery"] = json!(true);
        data
    }

    async fn same_candidate(
        &self,
        db: &mut PgConnection,
        scope: Scope<'_>,
        args: &Reserve,
    ) -> Result<bool, Error> {
        lock_series(db, self.series).await?;
        sqlx::query("SELECT 1 FROM checklist.objects WHERE id=$1 AND project_id=$2 FOR UPDATE")
            .bind(self.object)
            .bind(scope.0)
            .execute(&mut *db)
            .await?;
        // Read a fresh snapshot after locking. In particular, admission of a
        // commit locks the same object before it persists the queued operation.
        let digest = hash_bytes(&args.sha256)?;
        Ok(candidate(db, scope, args, &digest, Some(self.upload))
            .await?
            .as_ref()
            == Some(self))
    }
}

type Candidate = (Uuid, Uuid, Uuid, String, String, String, Option<i64>);

async fn candidate(
    db: &mut PgConnection,
    (project, issuer, authority): Scope<'_>,
    args: &Reserve,
    digest: &[u8; 32],
    upload: Option<Uuid>,
) -> Result<Option<InterruptedUpload>, Error> {
    if args.kind != Kind::SourceCapture
        || (args.object_series_id.is_some() || args.expected_object_id.is_some())
    {
        return Ok(None);
    }
    let row = sqlx::query_as::<_, Candidate>(include_str!("interrupted.sql"))
        .bind(project)
        .bind(args.task_id.as_deref())
        .bind(&args.name)
        .bind(args.size as i64)
        .bind(digest.as_slice())
        .bind(issuer.id)
        .bind(&authority.principal)
        .bind(authority.issuer_generation)
        .bind(authority.grant_generation)
        .bind(authority.epoch)
        .bind(authority.incarnation)
        .bind(issuer.capability)
        .bind(upload)
        .fetch_optional(db)
        .await?;
    let Some((upload, object, series, bucket, staging, expires_at, ticket_revision)) = row else {
        return Ok(None);
    };
    let staging = Locator::new(&bucket, &staging)?;
    if staging.staging_upload() != Some(upload) {
        return Err(Error::Conflict);
    }
    Ok(Some(InterruptedUpload {
        upload,
        object,
        series,
        staging,
        expires_at,
        ticket_revision,
    }))
}
