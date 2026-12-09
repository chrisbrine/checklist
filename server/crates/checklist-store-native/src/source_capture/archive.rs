use super::{FORMAT, id, object_error, positive, rule, sha, uuid};
use checklist_domain::identity::Digest;
use checklist_object_operations::{
    backend::{Locator, Maintenance, ObjectProof},
    versions::{Kind, lock_ticket, removing},
};
use checklist_store_projects::ReadError;
use serde_json::Value;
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
        let stale = |_| rule("EVIDENCE_STALE");
        let bytes = positive(&record["bytes"]).map_err(stale)?;
        if bytes as u64 > Kind::SourceCapture.max_bytes() {
            return Err(rule("EVIDENCE_STALE"));
        }
        Ok(Self {
            object: uuid(&record["archive_object_id"]).map_err(stale)?,
            version: positive(&record["archive_object_version"]).map_err(stale)?,
            bytes,
            digest: sha(&record["archive_sha256"]).map_err(stale)?,
            attachment: id(&record["archive_attachment_id"]).map_err(stale)?,
        })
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
            .ok_or_else(|| rule("EVIDENCE_STALE"))?;
        if removing(db, self.object).await.map_err(object_error)? {
            return Err(rule("EVIDENCE_STALE"));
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

/// Short reader hold on the exact immutable version. The caller commits the
/// acquisition transaction before opening the backend.
#[derive(Clone)]
pub struct ArchiveHold {
    id: String,
    archive: Archive,
    version: Version,
}

/// The backend served the complete archive and its bytes matched the digest.
/// The shared loader still checks this proof against current SQL state.
pub struct VerifiedArchive(ArchiveHold);

impl ArchiveHold {
    pub async fn verify(&self, backend: &Maintenance) -> Result<VerifiedArchive, ReadError> {
        let stale = || rule("EVIDENCE_STALE");
        let locator =
            Locator::new(&self.version.bucket, &self.version.object_key).map_err(|_| stale())?;
        if !locator.is_final_managed() {
            return Err(stale());
        }
        let expected = ObjectProof {
            bytes: self.archive.bytes as u64,
            sha256: self
                .archive
                .digest
                .as_bytes()
                .try_into()
                .map_err(|_| stale())?,
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(45),
            backend.verify(&locator, &expected),
        )
        .await
        .map_err(|_| stale())?
        .map_err(|_| stale())?;
        Ok(VerifiedArchive(self.clone()))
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
        .map_err(object_error)?;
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
    verified: &[VerifiedArchive],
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
    let held = verified
        .iter()
        .find(|proof| proof.0.archive == archive)
        .ok_or_else(|| rule("EVIDENCE_STALE"))?;
    let locks = if write { "FOR SHARE OF o,a,r" } else { "" };
    if archive.observe(db, project, task, locks).await? != held.0.version {
        return Err(rule("EVIDENCE_STALE"));
    }
    let statement = if write {
        "SELECT 1 FROM checklist.storage_holds WHERE id=$1 AND project_id=$2 AND object_id=$3
         AND attachment_id=$4 AND kind='reader' AND state='active' AND expires_at>clock_timestamp() FOR SHARE"
    } else {
        "SELECT 1 FROM checklist.storage_holds WHERE id=$1 AND project_id=$2 AND object_id=$3
         AND attachment_id=$4 AND kind='reader' AND state='active' AND expires_at>clock_timestamp()"
    };
    let active: Option<i32> = sqlx::query_scalar(statement)
        .bind(&held.0.id)
        .bind(project)
        .bind(archive.object)
        .bind(&archive.attachment)
        .fetch_optional(db)
        .await?;
    if active.is_none() {
        return Err(rule("EVIDENCE_STALE"));
    }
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
        "SELECT details || jsonb_build_object('capture_id',id) FROM checklist.workflow_records
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND parent_id=$4 AND family='source_capture' AND state='verified'{lock}"
    );
    let record: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(statement))
        .bind(project)
        .bind(task)
        .bind(capture)
        .bind(attempt)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| rule("EVIDENCE_STALE"))?;
    let _: Digest = sha(&record["sha256"]).map_err(|_| rule("EVIDENCE_STALE"))?;
    Ok(record)
}
