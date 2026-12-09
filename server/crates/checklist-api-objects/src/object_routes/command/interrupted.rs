//! Recover an interrupted source upload or replace its proven-empty reservation.

use checklist_object_operations::{
    backend::{Locator, Maintenance},
    uploads::{Reserve, Upload, check_quota},
    versions::{Authority, Error, Issuer, Kind, Objects, hash_bytes, lock_series, lock_ticket},
};
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

type Scope<'a> = (&'a str, &'a Issuer<'a>, &'a Authority);

#[derive(Clone, Eq, PartialEq)]
pub(super) struct InterruptedUpload {
    upload: Uuid,
    object: Uuid,
    series: Uuid,
    staging: Locator,
    destination: Locator,
    expires_at: String,
    ticket_revision: Option<i64>,
}

#[derive(Clone)]
pub(super) struct Recovery {
    candidate: InterruptedUpload,
    staged: bool,
}

impl InterruptedUpload {
    /// A trusted storage lookup runs after the authority and ticket locks are released.
    pub(super) async fn inspect(
        maintenance: &Maintenance,
        mut db: Transaction<'_, Postgres>,
        project: &str,
        issuer: &Issuer<'_>,
        args: &Reserve,
    ) -> Result<Option<Recovery>, Error> {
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
        let Ok(Ok(staged)) = tokio::time::timeout(Duration::from_secs(2), presence).await else {
            return Ok(None);
        };
        Ok((!staged || revision == candidate.ticket_revision)
            .then_some(Recovery { candidate, staged }))
    }
}

impl Recovery {
    pub(super) async fn resolve(
        &self,
        db: &mut PgConnection,
        objects: &Objects,
        (project, issuer): (&str, &Issuer<'_>),
        args: &Reserve,
        quota: Error,
    ) -> Result<Value, Error> {
        // The first reservation attempt took the authority, ticket and quota locks.
        let mut retry = db.begin().await?;
        let authority = issuer.lock(&mut retry, project).await?;
        let scope = (project, issuer, &authority);
        let old = &self.candidate;
        if !old.same_candidate(&mut retry, scope, args).await? {
            return Err(quota);
        }
        let revision = lock_ticket(&mut retry, project, args.task_id.as_deref()).await?;
        if self.staged && revision != old.ticket_revision {
            return Err(quota);
        }
        let result = if self.staged {
            Ok(old.staged_receipt(args))
        } else {
            quarantine(&mut retry, project, old, args).await?;
            objects
                .reserve(&mut retry, project, issuer, args)
                .await
                .map(|upload| json!(upload))
        };
        if result.is_ok() {
            retry.commit().await?;
        } else {
            retry.rollback().await?;
        }
        result
    }
}

impl InterruptedUpload {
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

type Candidate = (
    Uuid,
    Uuid,
    Uuid,
    String,
    String,
    String,
    String,
    Option<i64>,
);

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
    let Some((upload, object, series, bucket, staging, destination, expires_at, ticket_revision)) =
        row
    else {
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
        destination: Locator::new(&bucket, &destination)?,
        expires_at,
        ticket_revision,
    }))
}

async fn quarantine(
    db: &mut PgConnection,
    project: &str,
    old: &InterruptedUpload,
    args: &Reserve,
) -> Result<(), Error> {
    sqlx::query(
        "WITH quarantined_upload AS (
             UPDATE checklist.uploads SET state='quarantined',revision=revision+1 WHERE id=$1
         ), quarantined_object AS (
             UPDATE checklist.objects SET state='quarantined',revision=revision+1,updated_at=clock_timestamp()
             WHERE id=$2
         )
         INSERT INTO checklist.internal_receipts
         (id,project_id,family,revision,subject_id,state,created_at,details)
         VALUES($3,$4,'upload_cleanup',1,$5,'quarantined',clock_timestamp(),$6)",
    )
    .bind(old.upload)
    .bind(old.object)
    .bind(format!("upload-cleanup:{}", old.upload))
    .bind(project)
    .bind(old.upload.to_string())
    .bind(json!({
        "object_id":old.object,"staging":old.staging,"destination":old.destination,
        "size":args.size,"sha256":args.sha256,"reason":Error::SourceChanged.code()
    }))
    .execute(db)
    .await?;
    Ok(())
}
