//! Reservation and replay of exact staging uploads.

mod operation;
mod pending;
pub mod publication;

use crate::{
    backend::{Locator, SignedTransfer, Transfer},
    versions::{
        Authority, Error, GRANT_SECONDS, Grant, HOLD_SECONDS, Issuer, Kind, Objects, hash_bytes,
        lock_series, lock_ticket, timestamp,
    },
};
use pending::load;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

pub use operation::{CommitOperation, commit_proof_digest, lock_commit_scope};
pub use pending::Pending;
pub use publication::{
    Commit, CommitOutcome, CopyResult, Rejection, ReportCommit, ReportStage, VerifiedReportStage,
};

// Bound outstanding staged capacity per project before granting any PUTs.
const MAX_PENDING_UPLOADS: i64 = 32;
pub const MAX_PENDING_BYTES: u64 = 4 * 1024 * 1024 * 1024;

pub struct ReportReservation {
    pub task: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reserve {
    pub task_id: Option<String>,
    pub kind: Kind,
    pub object_series_id: Option<Uuid>,
    pub expected_object_id: Option<Uuid>,
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Upload {
    pub upload_id: Uuid,
    pub object_id: Uuid,
    pub object_series_id: Uuid,
    pub object_version: i64,
    pub size: u64,
    pub sha256: String,
    pub expires_at: String,
    pub state: String,
}

pub(super) fn require_report_issuer(issuer: &Issuer<'_>) -> Result<(), Error> {
    if issuer.owner || issuer.capability != "review_evidence_add" {
        return Err(Error::Forbidden);
    }
    Ok(())
}

impl Objects {
    pub async fn reserve(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        args: &Reserve,
    ) -> Result<Upload, Error> {
        self.require_signer()?;
        self.reserve_scoped(db, project, issuer, args).await
    }

    /// A report uses the same reservation and publication fences. Its bytes
    /// arrive in the authenticated command, so no external transfer is minted.
    pub async fn reserve_report(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        report: ReportReservation,
    ) -> Result<Uuid, Error> {
        require_report_issuer(issuer)?;
        let req = Reserve {
            task_id: Some(report.task),
            kind: Kind::Attachment,
            object_series_id: None,
            expected_object_id: None,
            name: "review-report.txt".into(),
            size: report.size,
            sha256: report.sha256,
        };
        self.reserve_scoped(db, project, issuer, &req)
            .await
            .map(|u| u.upload_id)
    }

    async fn reserve_scoped(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        args: &Reserve,
    ) -> Result<Upload, Error> {
        let digest = validate_reservation(issuer, args)?;
        let ticket = args.task_id.as_deref();
        let authority = issuer.lock(db, project).await?;
        let ticket_revision = lock_ticket(db, project, ticket).await?;
        check_quota(db, project, args.size).await?;

        let series = args.object_series_id.unwrap_or_else(Uuid::new_v4);
        let version = next_version(db, project, series, args).await?;
        let final_name = if args.kind == Kind::ProjectIcon {
            "icon.png"
        } else {
            &args.name
        };
        let final_key =
            self.final_key(project, ticket, args.kind, (series, version), final_name)?;
        let upload = Uuid::new_v4();
        let object = Uuid::new_v4();
        let staging = Locator::new(
            self.buckets.managed(),
            &format!("staging/{upload}/{}", args.name),
        )
        .map_err(|_| Error::InvalidInput)?;
        let expiry = insert_reservation(
            db,
            (project, ticket, issuer, &authority),
            (upload, object, series, version),
            (&final_key, &staging, args, &digest, ticket_revision),
        )
        .await?;
        Ok(Upload {
            upload_id: upload,
            object_id: object,
            object_series_id: series,
            object_version: version,
            size: args.size,
            sha256: args.sha256.clone(),
            expires_at: timestamp(expiry),
            state: "reserved".into(),
        })
    }

    /// Reissue a capability for the original reservation if the exact key has
    /// never been used. The edge independently admits that key at most once.
    pub async fn upload_handle(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        upload: Uuid,
    ) -> Result<Option<(SignedTransfer, String)>, Error> {
        let current = issuer.lock(db, project).await?;
        let Some(row) = load(db, project, issuer, upload, &current).await? else {
            return Ok(None);
        };
        let revision = match lock_ticket(db, project, row.ticket.as_deref()).await {
            Err(Error::Missing) => return Ok(None),
            result => result?,
        };
        sqlx::query("SELECT 1 FROM checklist.objects WHERE id=$1 FOR SHARE")
            .bind(row.object)
            .execute(&mut *db)
            .await?;
        let Some(row) = load(db, project, issuer, upload, &current).await? else {
            return Ok(None);
        };
        if row.ticket_revision != revision
            || row.state != "reserved"
            || row.expired
            || any_admission(db, upload).await?
        {
            return Ok(None);
        }
        self.sign(
            db,
            Grant {
                issuer,
                authority: &current,
                object: row.object,
                hold: None,
                upload: Some(upload),
                locator: row.staging,
                transfer: Transfer::Put {
                    bytes: row.proof.bytes,
                    sha256: row.proof.sha256,
                },
                bytes: row.proof.bytes,
                latest: row.expires - time::Duration::seconds(HOLD_SECONDS - GRANT_SECONDS),
            },
        )
        .await
    }
}

async fn insert_reservation(
    db: &mut PgConnection,
    (project, ticket, issuer, authority): (&str, Option<&str>, &Issuer<'_>, &Authority),
    (upload, object, series, version): (Uuid, Uuid, Uuid, i64),
    (final_key, staging, args, digest, ticket_revision): (
        &Locator,
        &Locator,
        &Reserve,
        &[u8; 32],
        Option<i64>,
    ),
) -> Result<OffsetDateTime, Error> {
    sqlx::query(include_str!("reserve_object.sql"))
        .bind(object)
        .bind(series)
        .bind(project)
        .bind(ticket)
        .bind(args.kind.as_str())
        .bind(version)
        .bind(final_key.bucket())
        .bind(final_key.key())
        .bind(&args.name)
        .bind(args.size as i64)
        .bind(digest.as_slice())
        .execute(&mut *db)
        .await?;
    Ok(sqlx::query_scalar(include_str!("reserve_upload.sql"))
        .bind(upload)
        .bind(object)
        .bind(&authority.principal)
        .bind(authority.grant_generation)
        .bind(staging.key())
        .bind(issuer.id)
        .bind(authority.issuer_generation)
        .bind(authority.epoch)
        .bind(authority.incarnation)
        .bind(issuer.capability)
        .bind(args.expected_object_id)
        .bind(ticket_revision)
        .fetch_one(db)
        .await?)
}

fn validate_reservation(issuer: &Issuer<'_>, args: &Reserve) -> Result<[u8; 32], Error> {
    let limit = args.kind.max_bytes();
    if args.size > limit {
        return Err(Error::TooLarge {
            size: args.size,
            limit,
        });
    }
    if args.name.contains('/')
        || !args.kind.valid_scope(args.task_id.as_deref(), issuer)
        || (args.object_series_id.is_some() != args.expected_object_id.is_some())
    {
        return Err(Error::InvalidInput);
    }
    if args.kind == Kind::ProjectImport && !issuer.owner && issuer.capability != "import_preview" {
        return Err(Error::Forbidden);
    }
    hash_bytes(&args.sha256)
}

/// Serialize changes to pending upload quota across series in this project.
pub async fn lock_quota(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 43405))")
        .bind(project)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn check_quota(db: &mut PgConnection, project: &str, size: u64) -> Result<(), Error> {
    lock_quota(db, project).await?;
    let (pending, bytes): (i64, i64) = sqlx::query_as(
        "SELECT count(*), COALESCE(SUM(o.size),0)::bigint FROM checklist.uploads u
             JOIN checklist.objects o ON o.id=u.object_id
             WHERE o.project_id=$1 AND u.state IN ('reserved','copying','copy_dispatched')
                AND u.expires_at > clock_timestamp()",
    )
    .bind(project)
    .fetch_one(db)
    .await?;
    if pending >= MAX_PENDING_UPLOADS || bytes as u64 + size > MAX_PENDING_BYTES {
        return Err(Error::UploadQuota(pending, bytes as u64, size));
    }
    Ok(())
}

async fn next_version(
    db: &mut PgConnection,
    project: &str,
    series: Uuid,
    args: &Reserve,
) -> Result<i64, Error> {
    lock_series(db, series).await?;
    let current = head(db, series).await?;
    if current != args.expected_object_id {
        return Err(Error::Conflict);
    }
    let Some(current) = current else { return Ok(1) };
    // The exact existing head must belong to the same target and still be live.
    sqlx::query_scalar::<_, i64>(
        "SELECT 1::bigint FROM checklist.objects WHERE id=$1 AND project_id=$2
                 AND ticket_id IS NOT DISTINCT FROM $3::text AND kind=$4
                 AND bucket_role='managed' AND state='available' FOR SHARE",
    )
    .bind(current)
    .bind(project)
    .bind(args.task_id.as_deref())
    .bind(args.kind.as_str())
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Missing)?;
    if crate::versions::removing(db, current).await? {
        return Err(Error::Conflict);
    }
    Ok(sqlx::query_scalar(
        "SELECT max(object_version)::bigint+1 FROM checklist.objects WHERE object_series_id=$1",
    )
    .bind(series)
    .fetch_one(db)
    .await?)
}

pub(super) async fn head(db: &mut PgConnection, series: Uuid) -> Result<Option<Uuid>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT object_id FROM checklist.object_references WHERE ref_kind='object_series'
         AND ref_id=$1 AND representation='current' AND active",
    )
    .bind(series.to_string())
    .fetch_optional(db)
    .await?)
}

async fn any_admission(db: &mut PgConnection, upload: Uuid) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.transfer_grants g
         JOIN checklist.transfer_admissions a ON a.grant_id=g.id WHERE g.upload_id=$1)",
    )
    .bind(upload)
    .fetch_one(db)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_reservation_checks_that_the_original_display_name_is_one_segment() {
        let issuer = Issuer {
            id: "fixture",
            owner: false,
            capability: "project_icon_import",
            write: true,
        };
        let mut input = Reserve {
            task_id: None,
            kind: Kind::ProjectIcon,
            object_series_id: None,
            expected_object_id: None,
            name: "photo.webp".into(),
            size: 120,
            sha256: "00".repeat(32),
        };
        assert!(validate_reservation(&issuer, &input).is_ok());
        input.name = "nested/photo.webp".into();
        assert!(matches!(
            validate_reservation(&issuer, &input),
            Err(Error::InvalidInput)
        ));
    }
}
