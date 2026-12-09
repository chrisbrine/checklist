//! Reservation and replay of exact staging uploads.

mod operation;
mod publication;

use crate::{
    backend::{Locator, ObjectProof, SignedTransfer, Transfer},
    versions::{
        Authority, Error, GRANT_SECONDS, Grant, HOLD_SECONDS, Issuer, Kind, Objects, hash_bytes,
        hash_text, lock_series, lock_ticket, timestamp,
    },
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, Row, postgres::PgRow};
use time::OffsetDateTime;
use uuid::Uuid;

pub use operation::{CommitOperation, commit_proof_digest, lock_commit_scope};
pub use publication::{
    Commit, CommitOutcome, CopyResult, Rejection, ReportCommit, ReportStage, VerifiedReportStage,
};

// Bound outstanding staged capacity per project before granting any PUTs.
const MAX_PENDING_UPLOADS: i64 = 32;
const MAX_PENDING_BYTES: u64 = 4 * 1024 * 1024 * 1024;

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
        if issuer.owner || issuer.capability != "review_evidence_add" {
            return Err(Error::Forbidden);
        }
        let reserved = self
            .reserve_scoped(
                db,
                project,
                issuer,
                &Reserve {
                    task_id: Some(report.task),
                    kind: Kind::Attachment,
                    object_series_id: None,
                    expected_object_id: None,
                    name: "review-report.txt".into(),
                    size: report.size,
                    sha256: report.sha256,
                },
            )
            .await?;
        Ok(reserved.upload_id)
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
        sqlx::query(
            "INSERT INTO checklist.objects
             (id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,object_key,
              display_name,size,sha256,state,created_at,updated_at)
             VALUES($1,$2,$3,$4,$5,1,$6,$7,$8,$9,$10,$11,'reserved',clock_timestamp(),clock_timestamp())",
        ).bind(object).bind(series).bind(project).bind(ticket).bind(args.kind.as_str()).bind(version)
        .bind(final_key.bucket()).bind(final_key.key()).bind(&args.name).bind(args.size as i64)
        .bind(digest.as_slice()).execute(&mut *db).await?;
        let expiry: OffsetDateTime = sqlx::query_scalar(
            "INSERT INTO checklist.uploads
             (id,object_id,principal,grant_generation,staging_key,expires_at,state,revision,
              issuer_id,issuer_generation,authority_epoch,incarnation,capability,previous_object_id,ticket_revision)
             VALUES ($1,$2,$3,$4,$5,clock_timestamp()+interval '24 hours','reserved',1,$6,$7,$8,$9,$10,$11,$12)
             RETURNING expires_at",
        ).bind(upload).bind(object).bind(&authority.principal).bind(authority.grant_generation)
        .bind(staging.key()).bind(issuer.id).bind(authority.issuer_generation).bind(authority.epoch)
        .bind(authority.incarnation).bind(issuer.capability).bind(args.expected_object_id)
        .bind(ticket_revision).fetch_one(db).await?;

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

fn validate_reservation(issuer: &Issuer<'_>, args: &Reserve) -> Result<[u8; 32], Error> {
    let limit = args.kind.max_bytes();
    if args.size > limit {
        return Err(Error::TooLarge {
            size: args.size,
            limit,
        });
    }
    let ticket = args.task_id.as_deref();
    if args.name.contains('/')
        || !args.kind.valid_scope(ticket, issuer)
        || (args.object_series_id.is_some() != args.expected_object_id.is_some())
    {
        return Err(Error::InvalidInput);
    }
    if args.kind == Kind::ProjectImport && !issuer.owner && issuer.capability != "import_preview" {
        return Err(Error::Forbidden);
    }
    hash_bytes(&args.sha256)
}

pub async fn check_quota(db: &mut PgConnection, project: &str, size: u64) -> Result<(), Error> {
    // Serialize the quota check across series in this project.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 43405))")
        .bind(project)
        .execute(&mut *db)
        .await?;

    let (pending, bytes): (i64, i64) = sqlx::query_as(
        "SELECT count(*), COALESCE(SUM(o.size),0)::bigint FROM checklist.uploads u
             JOIN checklist.objects o ON o.id=u.object_id
             WHERE o.project_id=$1 AND u.state IN ('reserved','copying','copy_dispatched')
                AND u.expires_at > clock_timestamp()",
    )
    .bind(project)
    .fetch_one(&mut *db)
    .await?;
    if pending >= MAX_PENDING_UPLOADS || bytes as u64 + size > MAX_PENDING_BYTES {
        return Err(Error::InFlight);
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
    let version =
        if let Some(current) = current {
            // Owning the series-ID is insufficient. Its exact existing head must
            // also belong to the same target and be unambiguously live.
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
            sqlx::query_scalar::<_, i64>(
            "SELECT max(object_version)::bigint+1 FROM checklist.objects WHERE object_series_id=$1",
        ).bind(series).fetch_one(&mut *db).await?
        } else {
            1
        };
    Ok(version)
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

struct Pending {
    object: Uuid,
    principal: String,
    series: Uuid,
    version: i64,
    ticket: Option<String>,
    ticket_revision: Option<i64>,
    previous: Option<Uuid>,
    command: Option<Uuid>,
    staging: Locator,
    final_key: Locator,
    proof: ObjectProof,
    expires: OffsetDateTime,
    expired: bool,
    state: String,
    kind: String,
    name: String,
}

impl Pending {
    fn from_row(row: PgRow) -> Result<Self, Error> {
        let bucket: &str = row.try_get("bucket")?;
        Ok(Self {
            object: row.try_get("object_id")?,
            principal: row.try_get("principal")?,
            series: row.try_get("object_series_id")?,
            version: row.try_get("version")?,
            ticket: row.try_get("ticket")?,
            ticket_revision: row.try_get("ticket_revision")?,
            previous: row.try_get("previous_object_id")?,
            command: row.try_get("commit_command_id")?,
            staging: Locator::new(bucket, row.try_get("staging_key")?)?,
            final_key: Locator::new(bucket, row.try_get("object_key")?)?,
            proof: ObjectProof {
                bytes: row.try_get::<i64, _>("size")? as u64,
                sha256: row
                    .try_get::<Vec<u8>, _>("sha256")?
                    .try_into()
                    .map_err(|_| Error::SourceChanged)?,
            },
            expires: row.try_get("expires_at")?,
            expired: row.try_get("expired")?,
            state: row.try_get("state")?,
            kind: row.try_get("kind")?,
            name: row.try_get("display_name")?,
        })
    }

    fn receipt(&self, upload: Uuid) -> Upload {
        Upload {
            upload_id: upload,
            object_id: self.object,
            object_series_id: self.series,
            object_version: self.version,
            size: self.proof.bytes,
            sha256: hash_text(&self.proof.sha256),
            expires_at: timestamp(self.expires),
            state: self.state.clone(),
        }
    }
}

async fn load(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    upload: Uuid,
    current: &Authority,
) -> Result<Option<Pending>, Error> {
    let row = sqlx::query(
        "SELECT u.object_id,u.principal::text,o.object_series_id,o.object_version::bigint AS version,
                o.ticket_id::text AS ticket,u.ticket_revision::bigint AS ticket_revision,
                u.previous_object_id,u.commit_command_id,u.staging_key,o.bucket,o.object_key,
                o.size::bigint AS size,o.sha256::bytea AS sha256,u.expires_at,o.kind,o.display_name,
                u.expires_at <= clock_timestamp() AS expired,u.state
         FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
         WHERE u.id=$1 AND o.project_id=$2 AND u.issuer_id=$3 AND u.principal=$4
          AND u.issuer_generation=$5 AND u.grant_generation=$6 AND u.authority_epoch=$7 AND u.incarnation=$8
          AND u.capability=$9 AND u.staging_version IS NULL AND o.provider_version IS NULL
          AND o.bucket_role='managed'",
    ).bind(upload).bind(project).bind(issuer.id).bind(&current.principal).bind(current.issuer_generation)
    .bind(current.grant_generation).bind(current.epoch).bind(current.incarnation).bind(issuer.capability)
    .fetch_optional(db).await?;
    row.map(Pending::from_row).transpose()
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
