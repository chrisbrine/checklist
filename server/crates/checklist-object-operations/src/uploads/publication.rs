mod icon;
pub mod links;
mod rejection;

pub use rejection::Rejection;

pub use checklist_store_media_inspection::attachment_media;

use links::{publish, verify_target};

use super::{Pending, Upload, any_admission, load};
use crate::{
    backend::{self, Locator, ObjectProof},
    versions::{Error, Issuer, Objects, hash_text, lock_series},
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
    icon: bool,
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

pub struct CopyResult<'a> {
    commit: &'a Commit,
    state: Option<CopyState>,
    normalized: Option<ObjectProof>,
    head: Option<Vec<u8>>,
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
    InvalidIcon(checklist_store_media_inspection::IconError),
}

pub struct ReportCommit {
    pub upload: Uuid,
    pub command: Uuid,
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

    pub async fn claim_attachment_commit(
        &self,
        db: &mut PgConnection,
        project: &str,
        issuer: &Issuer<'_>,
        (upload, command): (Uuid, Uuid),
        (ticket, name, sha256, revision): (&str, &str, &[u8], Option<i64>),
    ) -> Result<(), Error> {
        let row = claimable(db, project, issuer, upload, command, None).await?;
        if row.kind != "attachment"
            || row.previous.is_some()
            || row.ticket.as_deref() != Some(ticket)
            || row.name != name
            || row.proof.sha256.as_slice() != sha256
            || revision.is_some_and(|revision| row.ticket_revision != Some(revision))
        {
            return Err(Error::Conflict);
        }
        claim(db, upload, command, row).await.map(|_| ())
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
        report: ReportCommit,
        verified: Option<&VerifiedReportStage>,
    ) -> Result<Upload, Error> {
        let ReportCommit { upload, command } = report;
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
            icon: row.kind == "project_icon",
        })
    }

    /// No PostgreSQL writer is held while Garage sends, copies or verifies bytes.
    pub async fn copy<'a>(&self, commit: &'a Commit) -> Result<CopyResult<'a>, Error> {
        self.copy_with_reservation(commit, |_| None).await
    }

    pub async fn copy_with_reservation<'a>(
        &self,
        commit: &'a Commit,
        reserve: impl FnOnce(usize) -> Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Result<CopyResult<'a>, Error> {
        if commit.icon && matches!(commit.mode, CommitMode::Dispatch) {
            return icon::copy(&self.maintenance, commit, reserve).await;
        }
        let (state, head) = match commit.mode {
            CommitMode::Dispatch => {
                let (state, head) = self.dispatch(commit).await?;
                (Some(state), head)
            }
            CommitMode::ReadBack => {
                let (state, head) = self.read_back(commit).await?;
                (Some(state), head)
            }
            CommitMode::Terminal => (None, None),
        };
        Ok(CopyResult { commit, state, normalized: None, head })
    }

    async fn dispatch(&self, commit: &Commit) -> Result<(CopyState, Option<Vec<u8>>), Error> {
        let limit = attachment_media::SNIFF_BYTES;
        match self.maintenance.finalize_with_head(&commit.staged, &commit.destination, &commit.proof, limit).await {
            Ok(head) => Ok((CopyState::Verified, Some(head))),
            Err(backend::Error::Unverified | backend::Error::Missing) => Ok((CopyState::Unusable, None)),
            Err(backend::Error::Conflict | backend::Error::Store) => self.read_back(commit).await,
            Err(other) => Err(other.into()),
        }
    }

    async fn read_back(&self, commit: &Commit) -> Result<(CopyState, Option<Vec<u8>>), Error> {
        read_back(&self.maintenance, &commit.destination, &commit.proof).await
    }

    /// Compare the original ticket and logical head again. Only publish a
    /// verified dispatch for this exact command; existing immutable refs stay.
    pub async fn finish_commit(
        &self, db: &mut PgConnection, project: &str, issuer: &Issuer<'_>, copied: CopyResult<'_>,
    ) -> Result<CommitOutcome, Error> {
        let CopyResult { commit, state, normalized, head } = copied;
        let row = locked(db, project, issuer, commit.upload).await?;
        let expected = if row.state == "copying" {
            &commit.proof
        } else {
            normalized.as_ref().unwrap_or(&commit.proof)
        };
        if row.command != Some(commit.command)
            || row.final_key != commit.destination
            || row.staging != commit.staged
            || row.proof != *expected
        {
            return Err(Error::Conflict);
        }
        let rejection = match (row.state.as_str(), state) {
            ("published", _) => return Ok(CommitOutcome::Published(row.receipt(commit.upload))),
            ("quarantined", _) => return cleanup_outcome(db, commit.upload).await,
            ("copying", Some(CopyState::InvalidIcon(error))) => Some(Rejection::InvalidIcon(error)),
            ("copying", Some(CopyState::Unusable)) if commit.icon => Some(Rejection::SourceChanged),
            ("copy_dispatched", Some(CopyState::Unusable)) => Some(Rejection::SourceChanged),
            ("copy_dispatched", Some(CopyState::Verified)) | ("copying", _) => {
                check_publication_target(db, &row).await?
            }
            _ => return Err(Error::InFlight),
        };
        if let Some(reason) = rejection {
            quarantine(db, project, &row, commit, reason).await?;
            return Ok(CommitOutcome::Rejected(reason));
        }

        publish(db, project, issuer.owner, &row, commit.upload, head.as_deref()).await
    }
}

async fn read_back(
    maintenance: &backend::Maintenance,
    destination: &Locator,
    proof: &ObjectProof,
) -> Result<(CopyState, Option<Vec<u8>>), Error> {
    match maintenance.verify_with_head(destination, proof, attachment_media::SNIFF_BYTES).await {
        Ok(head) => Ok((CopyState::Verified, Some(head))),
        Err(backend::Error::Unverified) => Ok((CopyState::Unusable, None)),
        // A publisher could still be writing. Missing bytes prove no outcome.
        Err(backend::Error::Missing | backend::Error::Store) => Ok((CopyState::Unknown, None)),
        Err(other) => Err(other.into()),
    }
}

async fn check_publication_target(
    db: &mut PgConnection,
    row: &Pending,
) -> Result<Option<Rejection>, Error> {
    if row.expired {
        return Ok(Some(Rejection::Expired));
    }
    match verify_target(db, row).await {
        Ok(()) if row.state == "copying" => Err(Error::InFlight),
        Ok(()) => Ok(None),
        Err(Error::Conflict) => Ok(Some(Rejection::TargetChanged)),
        Err(error) => Err(error),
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
    let reason = Rejection::from_code(&reason).ok_or(Error::Conflict)?;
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
