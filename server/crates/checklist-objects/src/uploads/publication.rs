use super::{Pending, Upload, any_admission, head, load};
use crate::{
    backend::{self, Locator, ObjectProof},
    versions::{Error, Issuer, Objects, hash_text, lock_series, removing},
};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

pub struct Commit {
    upload: Uuid,
    command: Uuid,
    staged: Locator,
    destination: Locator,
    proof: ObjectProof,
    mode: CommitMode,
}

pub struct ReportStage {
    upload: Uuid,
    command: Uuid,
    locator: Locator,
    proof: ObjectProof,
}

pub struct VerifiedReportStage(ReportStage);

enum CommitMode {
    Dispatch,
    ReadBack,
    Terminal,
}

pub enum CommitOutcome {
    Published(Upload),
    Rejected(Rejection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    SourceChanged,
    TargetChanged,
    Expired,
}

impl Rejection {
    pub fn error(self) -> Error {
        match self {
            Self::SourceChanged => Error::SourceChanged,
            Self::TargetChanged => Error::Conflict,
            Self::Expired => Error::Unavailable,
        }
    }
}

pub struct CopyResult<'a> {
    commit: &'a Commit,
    state: Option<CopyState>,
}

impl CopyResult<'_> {
    pub fn verified(&self) -> bool {
        matches!(self.state, Some(CopyState::Verified))
    }

    pub(super) fn matches(&self, upload: Uuid, command: Uuid) -> bool {
        self.commit.upload == upload && self.commit.command == command
    }
}

enum CopyState {
    Verified,
    Unknown,
    Unusable,
}

impl Objects {
    pub async fn prepare_report_stage(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        upload: Uuid,
        command: Uuid,
    ) -> Result<Option<ReportStage>, Error> {
        if issuer.owner || issuer.capability != "review_evidence_add" {
            return Err(Error::Forbidden);
        }
        let row = locked(db, project, issuer, upload).await?;
        if row.kind != "attachment" || row.previous.is_some() {
            return Err(Error::Conflict);
        }
        if row.command == Some(command) {
            return Ok(None);
        }
        if row.command.is_some() || row.state != "reserved" || row.expired {
            return Err(Error::Unavailable);
        }
        verify_target(db, &row).await?;
        Ok(Some(ReportStage {
            upload,
            command,
            locator: row.staging,
            proof: row.proof,
        }))
    }

    pub async fn stage_report_bytes(
        &self,
        stage: ReportStage,
        bytes: &[u8],
    ) -> Result<VerifiedReportStage, Error> {
        self.maintenance
            .put_report_staging(&stage.locator, &stage.proof, bytes)
            .await?;
        Ok(VerifiedReportStage(stage))
    }

    /// Validate the staging reservation while admitting the command.
    pub async fn check_commit(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        upload: Uuid,
        command: Uuid,
    ) -> Result<(), Error> {
        claimable(db, project, issuer, upload, command, None)
            .await
            .map(|_| ())
    }

    /// Close PUT admission and reserve this commit UUID before any Garage I/O.
    pub async fn claim_commit(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        upload: Uuid,
        command: Uuid,
    ) -> Result<Upload, Error> {
        let row = claimable(db, project, issuer, upload, command, None).await?;
        claim(db, upload, command, row).await
    }

    /// The private byte writer has a verified read-back of this reservation
    /// instead of a transfer admission. Regular uploads still require the edge.
    pub async fn claim_report_commit(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        upload: Uuid,
        command: Uuid,
        verified: Option<&VerifiedReportStage>,
    ) -> Result<Upload, Error> {
        if issuer.owner || issuer.capability != "review_evidence_add" {
            return Err(Error::Forbidden);
        }
        let row = claimable(db, project, issuer, upload, command, verified).await?;
        claim(db, upload, command, row).await
    }

    /// The observed state chooses the only allowed resume path. A consumed
    /// destination can be verified after a crash, but it can never be written again.
    pub async fn prepare_commit(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        upload: Uuid,
        command: Uuid,
    ) -> Result<Commit, Error> {
        let row = locked(db, project, issuer, upload).await?;
        if row.command != Some(command) {
            return Err(Error::Conflict);
        }
        let mode = match row.state.as_str() {
            "copying" => CommitMode::Dispatch,
            "copy_dispatched" => CommitMode::ReadBack,
            "published" | "quarantined" => CommitMode::Terminal,
            _ => return Err(Error::Unavailable),
        };
        Ok(Commit {
            upload,
            command,
            staged: row.staging,
            destination: row.final_key,
            proof: row.proof,
            mode,
        })
    }

    /// No PostgreSQL writer is held while Garage sends, copies or verifies bytes.
    pub async fn copy<'a>(&self, commit: &'a Commit) -> Result<CopyResult<'a>, Error> {
        let state = match commit.mode {
            CommitMode::Dispatch => Some(self.dispatch(commit).await?),
            CommitMode::ReadBack => Some(self.read_back(commit).await?),
            CommitMode::Terminal => None,
        };
        Ok(CopyResult { commit, state })
    }

    async fn dispatch(&self, commit: &Commit) -> Result<CopyState, Error> {
        // finalize makes the reserved -> dispatched claim in its own transaction.
        // If another publisher won the claim, only exact final readback is allowed.
        match self
            .maintenance
            .finalize(&commit.staged, &commit.destination, &commit.proof)
            .await
        {
            Ok(()) => Ok(CopyState::Verified),
            Err(backend::Error::Unverified | backend::Error::Missing) => Ok(CopyState::Unusable),
            Err(backend::Error::Conflict | backend::Error::Store) => self.read_back(commit).await,
            Err(other) => Err(other.into()),
        }
    }

    async fn read_back(&self, commit: &Commit) -> Result<CopyState, Error> {
        match self
            .maintenance
            .verify(&commit.destination, &commit.proof)
            .await
        {
            Ok(()) => Ok(CopyState::Verified),
            Err(backend::Error::Unverified) => Ok(CopyState::Unusable),
            // Another request could still be copying. Missing bytes are not
            // proof that a dispatched copy has finished.
            Err(backend::Error::Missing | backend::Error::Store) => Ok(CopyState::Unknown),
            Err(other) => Err(other.into()),
        }
    }

    /// Compare the original ticket and logical head again. Only publish a
    /// verified dispatch for this exact command; existing immutable refs stay.
    pub async fn finish_commit(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        copied: CopyResult<'_>,
    ) -> Result<CommitOutcome, Error> {
        let CopyResult { commit, state } = copied;
        let row = locked(db, project, issuer, commit.upload).await?;
        if row.command != Some(commit.command)
            || row.final_key != commit.destination
            || row.staging != commit.staged
            || row.proof.bytes != commit.proof.bytes
            || row.proof.sha256 != commit.proof.sha256
        {
            return Err(Error::Conflict);
        }
        let rejection = match (row.state.as_str(), state) {
            ("published", _) => return Ok(CommitOutcome::Published(row.receipt(commit.upload))),
            ("quarantined", _) => return cleanup_outcome(db, commit.upload).await,
            ("copy_dispatched", Some(CopyState::Unusable)) => Some(Rejection::SourceChanged),
            ("copy_dispatched", Some(CopyState::Verified)) | ("copying", _) => {
                let reason = if row.expired {
                    Some(Rejection::Expired)
                } else {
                    match verify_target(db, &row).await {
                        Ok(()) => None,
                        Err(Error::Conflict) => Some(Rejection::TargetChanged),
                        Err(error) => return Err(error),
                    }
                };
                if reason.is_none() && row.state == "copying" {
                    return Err(Error::InFlight);
                }
                reason
            }
            _ => return Err(Error::InFlight),
        };
        if let Some(reason) = rejection {
            quarantine(db, project, &row, commit, reason).await?;
            return Ok(CommitOutcome::Rejected(reason));
        }

        let moved = sqlx::query(
            "UPDATE checklist.objects o SET state='available',revision=revision+1,updated_at=clock_timestamp(),
                retain_until=(SELECT t.closed_at+make_interval(days=>p.closed_days)
                   FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
                   WHERE t.project_id=o.project_id AND t.id=o.ticket_id)
             WHERE id=$1 AND state='verifying'",
        ).bind(row.object).execute(&mut *db).await?;
        if moved.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        replace_link(db, project, &row, "object_series", "current").await?;
        if row.kind == "attachment" {
            publish_attachment(db, project, &row, issuer.owner).await?;
        }
        sqlx::query(
            "UPDATE checklist.uploads SET state='published',revision=revision+1 WHERE id=$1",
        )
        .bind(commit.upload)
        .execute(db)
        .await?;
        let mut receipt = row.receipt(commit.upload);
        receipt.state = "published".into();
        Ok(CommitOutcome::Published(receipt))
    }
}

async fn claim(
    db: &mut PgConnection,
    upload: Uuid,
    command: Uuid,
    row: Pending,
) -> Result<Upload, Error> {
    if row.command.is_some() {
        return Ok(row.receipt(upload));
    }
    sqlx::query(
        "UPDATE checklist.objects SET state='verifying',revision=revision+1,updated_at=clock_timestamp()
         WHERE id=$1 AND state='reserved'",
    ).bind(row.object).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.uploads SET state='copying',commit_command_id=$2,revision=revision+1
         WHERE id=$1",
    )
    .bind(upload)
    .bind(command)
    .execute(db)
    .await?;
    let mut receipt = row.receipt(upload);
    receipt.state = "copying".into();
    Ok(receipt)
}

async fn claimable(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    upload: Uuid,
    command: Uuid,
    report: Option<&VerifiedReportStage>,
) -> Result<Pending, Error> {
    let row = locked(db, project, issuer, upload).await?;
    if let Some(prior) = row.command {
        return if prior == command {
            Ok(row)
        } else {
            Err(Error::Conflict)
        };
    }
    if row.state != "reserved" || row.expired {
        return Err(Error::Unavailable);
    }
    verify_target(db, &row).await?;
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.transfer_grants g
         JOIN checklist.transfer_admissions a ON a.grant_id=g.id
         WHERE g.upload_id=$1 AND a.finished_at IS NULL AND a.deadline > clock_timestamp())",
    )
    .bind(upload)
    .fetch_one(&mut *db)
    .await?;
    let staged = match report {
        Some(VerifiedReportStage(proof)) => {
            proof.upload == upload
                && proof.command == command
                && proof.locator == row.staging
                && proof.proof.bytes == row.proof.bytes
                && proof.proof.sha256 == row.proof.sha256
        }
        None => any_admission(db, upload).await?,
    };
    if active || !staged {
        return Err(Error::InFlight);
    }
    Ok(row)
}

async fn quarantine(
    db: &mut PgConnection,
    project: &str,
    row: &Pending,
    commit: &Commit,
    reason: Rejection,
) -> Result<(), Error> {
    let updated = sqlx::query(
        "UPDATE checklist.objects SET state='quarantined',revision=revision+1,updated_at=clock_timestamp()
         WHERE id=$1 AND state='verifying'",
    )
    .bind(row.object)
    .execute(&mut *db)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    sqlx::query("UPDATE checklist.uploads SET state='quarantined',revision=revision+1 WHERE id=$1")
        .bind(commit.upload)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO checklist.internal_receipts
         (id,project_id,family,revision,subject_id,state,created_at,details)
         VALUES($1,$2,'upload_cleanup',1,$3,'quarantined',clock_timestamp(),$4)",
    )
    .bind(format!("upload-cleanup:{}", commit.upload))
    .bind(project)
    .bind(commit.upload.to_string())
    .bind(json!({
        "object_id": row.object, "command_id": commit.command,
        "staging": row.staging, "destination": row.final_key,
        "size": row.proof.bytes, "sha256": hash_text(&row.proof.sha256),
        "reason": reason.error().code()
    }))
    .execute(db)
    .await?;
    Ok(())
}

async fn cleanup_outcome(db: &mut PgConnection, upload: Uuid) -> Result<CommitOutcome, Error> {
    let reason: String = sqlx::query_scalar(
        "SELECT details->>'reason' FROM checklist.internal_receipts
         WHERE id=$1 AND family='upload_cleanup' AND state='quarantined'",
    )
    .bind(format!("upload-cleanup:{upload}"))
    .fetch_optional(db)
    .await?
    .ok_or(Error::Conflict)?;
    let reason = match reason.as_str() {
        "SOURCE_CHANGED" => Rejection::SourceChanged,
        "REVISION_CONFLICT" => Rejection::TargetChanged,
        "OBJECT_UNAVAILABLE" => Rejection::Expired,
        _ => return Err(Error::Conflict),
    };
    Ok(CommitOutcome::Rejected(reason))
}

async fn locked(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    upload: Uuid,
) -> Result<Pending, Error> {
    let current = issuer.lock(db, project).await?;
    let row = load(db, project, issuer, upload, &current)
        .await?
        .ok_or(Error::Missing)?;
    // Even an unavailable ticket remains part of the fence for a proved orphan.
    if let Some(ticket) = &row.ticket {
        sqlx::query("SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND id=$2 FOR SHARE")
            .bind(project)
            .bind(ticket)
            .execute(&mut *db)
            .await?;
    }
    lock_series(db, row.series).await?;
    sqlx::query("SELECT 1 FROM checklist.objects WHERE id=$1 FOR UPDATE")
        .bind(row.object)
        .execute(&mut *db)
        .await?;
    // Reload after locking: concurrent progress can only move the state forward.
    load(db, project, issuer, upload, &current)
        .await?
        .ok_or(Error::Missing)
}

async fn verify_target(db: &mut PgConnection, row: &Pending) -> Result<(), Error> {
    let revision: Option<i64> = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE (project_id,id) =
           (SELECT project_id,ticket_id FROM checklist.objects WHERE id=$1)
         AND NOT purged AND NOT trashed",
    )
    .bind(row.object)
    .fetch_optional(&mut *db)
    .await?;
    if row.ticket_revision != revision || head(db, row.series).await? != row.previous {
        return Err(Error::Conflict);
    }
    if let Some(previous) = row.previous {
        sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM checklist.objects WHERE id=$1 AND state='available' FOR SHARE",
        )
        .bind(previous)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Conflict)?;
        if removing(db, previous).await? {
            return Err(Error::Conflict);
        }
        if row.kind == "attachment" {
            sqlx::query_scalar::<_, i32>(
                "SELECT 1 FROM checklist.attachments a JOIN checklist.objects o ON o.project_id=a.project_id
                 WHERE o.id=$1 AND a.id=$2 AND a.task_id=o.ticket_id AND a.mode='managed' AND NOT a.unlinked
                 FOR UPDATE OF a",
            )
            .bind(row.object)
            .bind(row.series.to_string())
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Conflict)?;
        }
    }
    Ok(())
}

async fn replace_link(
    db: &mut PgConnection,
    project: &str,
    row: &Pending,
    kind: &str,
    representation: &str,
) -> Result<(), Error> {
    let series = row.series.to_string();
    if let Some(prior) = row.previous {
        sqlx::query(
            "UPDATE checklist.object_references SET active=false
             WHERE object_id=$1 AND project_id=$2 AND ref_kind=$3 AND ref_id=$4 AND representation=$5",
        ).bind(prior).bind(project).bind(kind).bind(&series).bind(representation)
        .execute(&mut *db).await?;
    }
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES($1,$2,$3,$4,$5,$6,true)",
    ).bind(row.object).bind(kind).bind(series).bind(representation).bind(project).bind(&row.ticket)
    .execute(db).await?;
    Ok(())
}

async fn publish_attachment(
    db: &mut PgConnection,
    project: &str,
    row: &Pending,
    owner: bool,
) -> Result<(), Error> {
    let id = row.series.to_string();
    let measured = row.proof.bytes as i64;
    let hash = row.proof.sha256.as_slice();
    if row.previous.is_none() {
        let origin = if owner { "human_ui" } else { "worker" };
        let details = serde_json::json!({ "author": row.principal, "origin": origin });
        sqlx::query(
            "INSERT INTO checklist.attachments
             (project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,created_at,details)
             VALUES ($1,$2,1,$3,$2,$4,'managed','available',$5,$6,clock_timestamp(),$7)",
        ).bind(project).bind(&id).bind(&row.ticket).bind(&row.name).bind(hash).bind(measured).bind(details)
         .execute(&mut *db).await?;
    } else {
        let updated = sqlx::query(
            "UPDATE checklist.attachments SET revision=revision+1,name=$4,availability='available',sha256=$5,size=$6
             WHERE project_id=$1 AND id=$2 AND task_id=$3 AND mode='managed' AND NOT unlinked",
        ).bind(project).bind(&id).bind(&row.ticket).bind(&row.name).bind(hash).bind(measured)
         .execute(&mut *db).await?;
        if updated.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
    }
    replace_link(db, project, row, "attachment", "original").await
}
