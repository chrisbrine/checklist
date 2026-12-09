use super::{FORMAT, id, object_error, positive, sha, stale, uuid};
use checklist_domain::identity::Digest;
use checklist_object_operations::{
    backend::{Error as BackendError, Locator, Maintenance, ObjectProof},
    versions::{Kind, lock_ticket, removing},
};
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgTransaction};
use uuid::Uuid;

#[derive(Clone, PartialEq)]
struct Archive {
    object: Uuid,
    version: i64,
    bytes: i64,
    digest: Digest,
    attachment: String,
}

impl Archive {
    fn from_record(record: &Value) -> Result<Self, ReadError> {
        let invalid = |field| {
            stale(
                "capture_metadata_invalid",
                json!({"capture_id":record["capture_id"],"required_field":field}),
                json!({"field_valid":false}),
            )
        };
        let bytes = positive(&record["bytes"]).map_err(|_| invalid("bytes"))?;
        if bytes as u64 > Kind::SourceCapture.max_bytes() {
            return Err(invalid("bytes"));
        }
        Ok(Self {
            object: uuid(&record["archive_object_id"]).map_err(|_| invalid("archive_object_id"))?,
            version: positive(&record["archive_object_version"])
                .map_err(|_| invalid("archive_object_version"))?,
            bytes,
            digest: sha(&record["archive_sha256"]).map_err(|_| invalid("archive_sha256"))?,
            attachment: id(&record["archive_attachment_id"])
                .map_err(|_| invalid("archive_attachment_id"))?,
        })
    }

    fn expected(&self) -> Value {
        json!({"object_id":self.object,"object_version":self.version,
            "attachment_id":self.attachment,"bytes":self.bytes,"sha256":self.digest})
    }

    async fn observe(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
        locks: &'static str,
    ) -> Result<Version, ReadError> {
        let statement = format!("{} {locks}", include_str!("review.sql").trim_end());
        let observed = sqlx::query_as(sqlx::AssertSqlSafe(statement))
            .bind(self.object)
            .bind(project)
            .bind(task)
            .bind(self.version)
            .bind(self.bytes)
            .bind(self.digest.as_bytes())
            .bind(&self.attachment)
            .fetch_optional(&mut *db)
            .await?
            .ok_or_else(|| {
                stale(
                    "archive_unavailable",
                    self.expected(),
                    json!({"state":"original_not_matched"}),
                )
            })?;
        if removing(db, self.object)
            .await
            .map_err(|error| object_error(error, self.object))?
        {
            return Err(stale(
                "archive_unavailable",
                self.expected(),
                json!({"state":"removal_pending"}),
            ));
        }
        Ok(observed)
    }
}

#[derive(Clone, PartialEq, sqlx::FromRow)]
struct Version {
    bucket: String,
    object_key: String,
    object_revision: i64,
    attachment_revision: i64,
}

impl Version {
    fn revisions(&self) -> Value {
        json!({"object_revision":self.object_revision,"attachment_revision":self.attachment_revision})
    }
}

/// Short reader hold on the exact immutable version. The caller commits the
/// acquisition transaction before opening the backend.
#[derive(Clone)]
pub struct ArchiveHold {
    id: String,
    archive: Archive,
    version: Version,
}

/// The backend check for one held object. A successful result proves the bytes.
/// The shared loader still checks it against current SQL state.
pub struct ArchiveVerification {
    held: ArchiveHold,
    outcome: Result<(), &'static str>,
}

impl ArchiveVerification {
    async fn require_active(
        &self,
        db: &mut PgConnection,
        project: &str,
        write: bool,
    ) -> Result<(), ReadError> {
        let archive = &self.held.archive;
        let statement = if write {
            "SELECT 1 FROM checklist.storage_holds WHERE id=$1 AND project_id=$2 AND object_id=$3
         AND attachment_id=$4 AND kind='reader' AND state='active' AND expires_at>clock_timestamp() FOR SHARE"
        } else {
            "SELECT 1 FROM checklist.storage_holds WHERE id=$1 AND project_id=$2 AND object_id=$3
         AND attachment_id=$4 AND kind='reader' AND state='active' AND expires_at>clock_timestamp()"
        };
        let active: Option<i32> = sqlx::query_scalar(statement)
            .bind(&self.held.id)
            .bind(project)
            .bind(archive.object)
            .bind(&archive.attachment)
            .fetch_optional(db)
            .await?;
        if active.is_none() {
            return Err(stale(
                "archive_hold_expired",
                json!({"object_id":archive.object,"hold":"active"}),
                json!({"hold":"expired_or_released"}),
            ));
        }
        Ok(())
    }
}

impl ArchiveHold {
    pub async fn verify(
        &self,
        backend: &Maintenance,
        deadline: tokio::time::Instant,
    ) -> ArchiveVerification {
        let outcome = tokio::time::timeout_at(deadline, self.verify_bytes(backend))
            .await
            .unwrap_or(Err("deadline_exceeded"));
        ArchiveVerification {
            held: self.clone(),
            outcome,
        }
    }

    async fn verify_bytes(&self, backend: &Maintenance) -> Result<(), &'static str> {
        let locator = Locator::new(&self.version.bucket, &self.version.object_key)
            .map_err(|_| "invalid_locator")?;
        if !locator.is_final_managed() {
            return Err("invalid_locator");
        }
        let expected = ObjectProof {
            bytes: self.archive.bytes as u64,
            sha256: self
                .archive
                .digest
                .as_bytes()
                .try_into()
                .map_err(|_| "invalid_digest")?,
        };
        backend
            .verify(&locator, &expected)
            .await
            .map_err(|error| match error {
                BackendError::Missing => "object_missing",
                BackendError::Unverified => "bytes_not_matched",
                _ => "backend_unavailable",
            })
    }

    pub async fn release(&self, db: &mut PgConnection) -> Result<(), ReadError> {
        sqlx::query("UPDATE checklist.storage_holds SET state='released',revision=revision+1 WHERE id=$1 AND state='active'")
            .bind(&self.id)
            .execute(db)
            .await?;
        Ok(())
    }
}

/// Prepare an authorized source target on the primary. Imported captures have
/// no machine archive. This transaction takes the normal ticket/object fence.
pub async fn hold_record(
    db: &mut PgTransaction<'_>,
    project: &str,
    task: &str,
    attempt: &str,
    capture: &str,
) -> Result<Option<ArchiveHold>, ReadError> {
    let record = stored_record(db, project, task, attempt, capture, false).await?;
    if record["format"] != FORMAT {
        return Ok(None);
    }
    let archive = Archive::from_record(&record)?;
    lock_ticket(db, project, Some(task))
        .await
        .map_err(|error| object_error(error, archive.object))?;
    let version = archive
        .observe(db, project, task, "FOR UPDATE OF o FOR SHARE OF a,r")
        .await?;
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.storage_holds
         (id,project_id,object_id,attachment_id,revision,kind,state,expires_at)
         VALUES($1,$2,$3,$4,1,'reader','active',clock_timestamp()+interval '60 seconds')",
    )
    .bind(&id)
    .bind(project)
    .bind(archive.object)
    .bind(&archive.attachment)
    .execute(&mut **db)
    .await?;
    Ok(Some(ArchiveHold {
        id,
        archive,
        version,
    }))
}

pub struct CaptureTarget<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub attempt: &'a str,
    pub capture: &'a str,
}

/// Shared submit/review source loader. Call under the workflow fence for
/// writes. A machine record with no current verified archive fails closed.
pub async fn load_record(
    db: &mut PgConnection,
    target: CaptureTarget<'_>,
    verified: &[ArchiveVerification],
    write: bool,
) -> Result<Value, ReadError> {
    let CaptureTarget {
        project,
        task,
        attempt,
        capture,
    } = target;
    let record = stored_record(db, project, task, attempt, capture, write).await?;
    if record["format"] != FORMAT {
        return Ok(record);
    }
    let archive = Archive::from_record(&record)?;
    let locks = if write { "FOR SHARE OF o,a,r" } else { "" };
    let observed = archive.observe(db, project, task, locks).await?;
    let held = verified
        .iter()
        .find(|proof| proof.held.archive == archive)
        .ok_or_else(|| {
            stale(
                "archive_unverified",
                archive.expected(),
                json!({"state":"check_missing"}),
            )
        })?;
    held.outcome.map_err(|state| {
        stale(
            "archive_unverified",
            archive.expected(),
            json!({"state":state}),
        )
    })?;
    if observed != held.held.version {
        return Err(stale(
            "archive_revision_changed",
            held.held.version.revisions(),
            observed.revisions(),
        ));
    }
    held.require_active(db, project, write).await?;
    Ok(record)
}

async fn stored_record(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    attempt: &str,
    capture: &str,
    write: bool,
) -> Result<Value, ReadError> {
    let lock = if write { " FOR SHARE" } else { "" };
    let statement = format!(
        "SELECT parent_id,details || jsonb_build_object('capture_id',id) FROM checklist.workflow_records
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND family='source_capture' AND state='verified'{lock}"
    );
    let (parent, record): (Option<String>, Value) = sqlx::query_as(sqlx::AssertSqlSafe(statement))
        .bind(project)
        .bind(task)
        .bind(capture)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| {
            stale(
                "capture_missing",
                json!({"capture_id":capture,"attempt_id":attempt}),
                json!({"capture_found":false}),
            )
        })?;
    if parent.as_deref() != Some(attempt) {
        return Err(stale(
            "capture_attempt_mismatch",
            json!({"capture_id":capture,"attempt_id":attempt}),
            json!({"state":"capture belongs to an earlier attempt"}),
        ));
    }
    sha(&record["sha256"]).map_err(|_| {
        stale(
            "capture_metadata_invalid",
            json!({"capture_id":capture,"required_field":"sha256"}),
            json!({"field_valid":false}),
        )
    })?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_capture_metadata_names_the_required_field() {
        let Err(ReadError::Rule("EVIDENCE_STALE", details)) =
            Archive::from_record(&json!({"capture_id":"capture", "bytes":0}))
        else {
            panic!("an empty source archive must be refused");
        };
        assert_eq!(details["reason"], "capture_metadata_invalid");
        assert_eq!(details["expected"]["capture_id"], "capture");
        assert_eq!(details["expected"]["required_field"], "bytes");
        assert_eq!(details["actual"]["field_valid"], false);
        assert!(details["next_step"].is_string());
    }
}
