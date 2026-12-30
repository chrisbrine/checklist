use super::{CommitOutcome, Pending};
use crate::versions::{Error, hash_text};
use checklist_store_media_inspection::IconError;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    SourceChanged,
    TargetChanged,
    Expired,
    InvalidIcon(IconError),
}

impl Rejection {
    pub fn error(self) -> Error {
        match self {
            Self::SourceChanged => Error::SourceChanged,
            Self::TargetChanged => Error::Conflict,
            Self::Expired => Error::Unavailable,
            Self::InvalidIcon(error) => Error::Rule(error.code()),
        }
    }

    pub(super) fn from_code(code: &str) -> Option<Self> {
        match code {
            "SOURCE_CHANGED" => Some(Self::SourceChanged),
            "REVISION_CONFLICT" => Some(Self::TargetChanged),
            "OBJECT_UNAVAILABLE" => Some(Self::Expired),
            code => IconError::from_code(code).map(Self::InvalidIcon),
        }
    }
}

pub(super) async fn quarantine(
    db: &mut PgConnection,
    project: &str,
    row: &Pending,
    (upload, command): (Uuid, Uuid),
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
        .bind(upload)
        .execute(&mut *db)
        .await?;
    sqlx::query(
        "INSERT INTO checklist.internal_receipts
         (id,project_id,family,revision,subject_id,state,created_at,details)
         VALUES($1,$2,'upload_cleanup',1,$3,'quarantined',clock_timestamp(),$4)",
    )
    .bind(format!("upload-cleanup:{upload}"))
    .bind(project)
    .bind(upload.to_string())
    .bind(json!({
        "object_id": row.object, "command_id": command,
        "staging": row.staging, "destination": row.final_key,
        "size": row.proof.bytes, "sha256": hash_text(&row.proof.sha256),
        "reason": reason.error().code()
    }))
    .execute(db)
    .await?;
    Ok(())
}

pub(super) async fn cleanup_outcome(
    db: &mut PgConnection,
    upload: Uuid,
) -> Result<CommitOutcome, Error> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_rejections_recover_the_same_terminal_code() {
        for (reason, code) in [
            (IconError::TooLarge, "FILE_TOO_LARGE"),
            (IconError::Dimensions, "ICON_DIMENSIONS"),
            (IconError::Animated, "ICON_ANIMATED"),
            (IconError::Unsupported, "ICON_FORMAT_UNSUPPORTED"),
            (IconError::Malformed, "ICON_INVALID_IMAGE"),
        ] {
            let rejection = Rejection::InvalidIcon(reason);
            assert_eq!(rejection.error().code(), code);
            assert_eq!(Rejection::from_code(code), Some(rejection));
        }
    }
}
